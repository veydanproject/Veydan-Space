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
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch, Notify};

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

/// The most events that wait between the relays and the stream
/// (`Lane`), and the most bytes they may take: a catch-up of a busy group
/// fits many times over; past it the device is far behind anyway, and a
/// catch-up brings again what was dropped (`Resync`).
const LANE_MAX_EVENTS: usize = 20_000;
const LANE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// The events the relays sent, on their way to the stream the ingress
/// reads. nostr-sdk hands each one over in the read loop of its relay
/// (`Admit`), before its broadcast of notifications, which skips without a
/// word whatever a slow reader fell behind: a burst bigger than that
/// broadcast while the ingress wrote was lost (audit §4.2). Here an event
/// waits for the ingress instead, up to the bound; one dropped past it is
/// counted, and a catch-up asked for when it was a live subscription's.
#[derive(Default)]
struct Lane {
    state: Mutex<LaneState>,
    ready: Notify,
    dropped: AtomicU64,
}

#[derive(Default)]
struct LaneState {
    queue: VecDeque<(RawEvent, usize)>,
    bytes: usize,
    closed: bool,
}

impl Lane {
    /// Whether it was taken: false past the bound, or once closed.
    fn push(&self, raw: RawEvent, size: usize) -> bool {
        {
            let mut s = self.state.lock().unwrap();
            if s.closed || s.queue.len() >= LANE_MAX_EVENTS || s.bytes + size > LANE_MAX_BYTES {
                drop(s);
                self.dropped.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            s.bytes += size;
            s.queue.push_back((raw, size));
        }
        self.ready.notify_one();
        true
    }

    /// The next event, waited for; `None` once closed and empty.
    async fn pop(&self) -> Option<RawEvent> {
        loop {
            {
                let mut s = self.state.lock().unwrap();
                if let Some((raw, size)) = s.queue.pop_front() {
                    s.bytes -= size;
                    return Some(raw);
                }
                if s.closed {
                    return None;
                }
            }
            // A push between the look above and this wait leaves a permit.
            self.ready.notified().await;
        }
    }

    fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.ready.notify_one();
    }
}

/// What an event costs the lane: its content and tags, roughly.
fn size_of(event: &Event) -> usize {
    event.content.len() + event.tags.iter().map(|t| t.as_slice().iter().map(String::len).sum::<usize>() + 8).sum::<usize>() + 400
}

/// Takes every event a relay sends, each copy of each relay, onto the lane,
/// or, for a subscription of the channels, to their own queue: nostr-sdk
/// tells an event once per client (`ClientNotification::Event`, its tracker
/// of ids), so a copy that comes by a second relay, or again after the
/// ingress forgot it, would never reach the ingress — the copy of a group's
/// own server after one by a wrong relay was dropped, the history of a
/// private server put in again. The ingress dedups (`msg_events_raw`).
/// Never refuses an event.
struct Admit {
    lane: Arc<Lane>,
    live: Arc<Live>,
    resync: Arc<Resync>,
}

impl std::fmt::Debug for Admit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admit").finish_non_exhaustive()
    }
}

impl Admit {
    fn take(&self, relay_url: &nostr::types::url::RelayUrl, subscription_id: &SubscriptionId, event: &Event) {
        let Some(raw) = to_raw(event, EventSource::Relay { url: to_core_url(relay_url) }) else { return };
        if let Some(channels) = channel_sink_of_sub(subscription_id.as_str()) {
            // A module that stopped listening loses its own events; the
            // messenger's go on.
            let _ = channels.send(raw);
            return;
        }
        if !self.lane.push(raw, size_of(event)) && self.live.holds(subscription_id.as_str()) {
            // What a catch-up or a page brings is theirs to hand over; what
            // a live subscription loses only a catch-up brings back.
            let dropped = self.lane.dropped.load(Ordering::Relaxed);
            if dropped.is_power_of_two() {
                eprintln!("messenger relays: the ingress is behind, {dropped} events dropped on the way to it");
            }
            self.resync.want("events of a live subscription were dropped on the way to the ingress");
        }
    }
}

impl AdmitPolicy for Admit {
    fn admit_event<'a>(
        &'a self,
        relay_url: &'a nostr::types::url::RelayUrl,
        subscription_id: &'a SubscriptionId,
        event: &'a Event,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::result::Result<AdmitStatus, nostr_sdk::error::Error>> + Send + 'a>>
    {
        self.take(relay_url, subscription_id, event);
        Box::pin(async { Ok(AdmitStatus::Success) })
    }
}

/// How long a live subscription a relay closed with an error waits before
/// it is asked again, by the number of times it was closed since its last
/// EOSE: a hiccup of the relay's store (vrelay's `error: … ask again`),
/// «too many subscriptions» that a closed one relieved.
const CLOSED_BACKOFF: [Duration; 4] =
    [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(60)];
/// The least a subscription closed `rate-limited:` waits: the relay asked
/// for less, not for nothing.
const RATE_LIMITED_WAIT: Duration = Duration::from_secs(30);

/// What a `CLOSED` of a live subscription of ours leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnClosed {
    /// Asked again after this long.
    Reask(Duration),
    /// Left to what handles it already: nostr-sdk signs in and sends it
    /// again (`auth-required:`), the access of a private server
    /// (`restricted:`, `access_signals`).
    Leave,
    /// A request the relay will never take (`blocked:`, `invalid:`, …): a
    /// bug of ours, asked again it would be closed again.
    GiveUp,
}

/// nostr-sdk drops for good a subscription closed with `error:`, an unknown
/// prefix or none, and sends one closed `rate-limited:` again only at the
/// next connection (its `handle_relay_message`): either way the device is
/// deaf to it until the app starts again (audit §4.3).
fn on_closed(why: &str, closed_before: u32) -> OnClosed {
    let backoff = CLOSED_BACKOFF[(closed_before as usize).min(CLOSED_BACKOFF.len() - 1)];
    match MachineReadablePrefix::parse(why) {
        Some(MachineReadablePrefix::AuthRequired | MachineReadablePrefix::Restricted) => OnClosed::Leave,
        Some(
            MachineReadablePrefix::Blocked
            | MachineReadablePrefix::Invalid
            | MachineReadablePrefix::Pow
            | MachineReadablePrefix::Duplicate
            | MachineReadablePrefix::Unsupported,
        ) => OnClosed::GiveUp,
        Some(MachineReadablePrefix::RateLimited) => OnClosed::Reask(backoff.max(RATE_LIMITED_WAIT)),
        _ => OnClosed::Reask(backoff),
    }
}

/// The live subscriptions of the pool as it asked them (`Outbound::
/// Subscribe`), so that one a relay closed can be asked again with its own
/// filter, and how often each was closed by each relay since it last
/// answered.
#[derive(Default)]
struct Live {
    /// Id → the filter, the version of the request it came with, and when
    /// that request was made.
    subs: Mutex<HashMap<String, (Filter, u64, std::time::Instant)>>,
    next: AtomicU64,
    /// (relay, id) → closures since the last EOSE.
    closed: Mutex<HashMap<(String, String), u32>>,
    /// (relay, id) → what the relay said to the end of the request of `id`
    /// as it stands ([`Self::answered_by`]).
    answers: Mutex<HashMap<(String, String), Answer>>,
    /// The ids ever asked: the first request of one has no request before
    /// it whose answer could still be on its way.
    ever: Mutex<HashSet<String>>,
}

/// What a relay said to the end of a live request as it stands now.
#[derive(Clone, Copy, Debug)]
struct Answer {
    /// The EOSE that came under the id since the request was made.
    eose: u32,
    /// No EOSE of the request before can still be on its way: there was
    /// none before, or the relay had answered it for sure, or the relay
    /// was not connected when this one was made (it got this one alone).
    fresh: bool,
}

impl Answer {
    /// The relay answered this very request. A request sent again goes
    /// under the id of the one before (CLOSE, then REQ), so the first EOSE
    /// after it may be the old one's, unless none can be on its way; the
    /// second cannot be.
    fn certain(&self) -> bool {
        self.eose >= 2 || (self.eose >= 1 && self.fresh)
    }
}

impl Live {
    /// The request of `id` as it stands from now; `connected`: the relays
    /// of its scope that are connected, by the address the pool knows them
    /// under.
    fn put(&self, id: &str, filter: Filter, connected: &[String]) {
        let version = self.next.fetch_add(1, Ordering::Relaxed);
        self.subs.lock().unwrap().insert(id.to_string(), (filter, version, std::time::Instant::now()));
        let first = self.ever.lock().unwrap().insert(id.to_string());
        let mut answers = self.answers.lock().unwrap();
        let before: HashMap<String, Answer> =
            answers.iter().filter(|((_, sub), _)| sub == id).map(|((relay, _), a)| (relay.clone(), *a)).collect();
        answers.retain(|(_, sub), _| sub != id);
        for relay in connected {
            let fresh = before.get(relay).map_or(first, Answer::certain);
            answers.insert((relay.clone(), id.to_string()), Answer { eose: 0, fresh });
        }
    }

    fn remove(&self, id: &str) {
        self.subs.lock().unwrap().remove(id);
        self.answers.lock().unwrap().retain(|(_, sub), _| sub != id);
    }

    fn holds(&self, id: &str) -> bool {
        self.subs.lock().unwrap().contains_key(id)
    }

    fn version(&self, id: &str) -> Option<u64> {
        self.subs.lock().unwrap().get(id).map(|(_, v, _)| *v)
    }

    /// The filter of `id` while it is still the request of `version`.
    fn filter_of(&self, id: &str, version: u64) -> Option<Filter> {
        self.subs.lock().unwrap().get(id).filter(|(_, v, _)| *v == version).map(|(f, _, _)| f.clone())
    }

    /// Whether the relays answered the request of `id` as it stands, to
    /// its end: every one of `connected` did for sure ([`Answer::certain`]),
    /// or one did and `patience` has passed since the request was made (a
    /// relay that stalls does not hold the answer of the others for ever).
    /// Never without a connected relay, nor for an id not held.
    fn answered_by(&self, id: &str, connected: &[String], patience: Duration) -> bool {
        let Some(since) = self.subs.lock().unwrap().get(id).map(|(_, _, at)| *at) else { return false };
        let answers = self.answers.lock().unwrap();
        let certain = connected.iter().filter(|relay| answers.get(&((*relay).clone(), id.to_string())).is_some_and(Answer::certain)).count();
        certain > 0 && (certain == connected.len() || since.elapsed() >= patience)
    }

    /// One more closure of `id` by `relay`: how many there were before.
    fn closed_once_more(&self, relay: &str, id: &str) -> u32 {
        let mut closed = self.closed.lock().unwrap();
        let n = closed.entry((relay.to_string(), id.to_string())).or_default();
        let before = *n;
        *n = n.saturating_add(1);
        before
    }

    /// `relay` answered `id`: the next closure starts the backoff anew,
    /// and the answer counts for the request as it stands. A relay not
    /// known for this request was not connected when it was made: it got
    /// this request alone, so its answer is this one's.
    fn answered(&self, relay: &str, id: &str) {
        {
            let mut closed = self.closed.lock().unwrap();
            if !closed.is_empty() {
                closed.remove(&(relay.to_string(), id.to_string()));
            }
        }
        if !self.holds(id) {
            return;
        }
        let mut answers = self.answers.lock().unwrap();
        let answer = answers.entry((relay.to_string(), id.to_string())).or_insert(Answer { eose: 0, fresh: true });
        answer.eose = answer.eose.saturating_add(1);
    }
}

/// The pool's call for a catch-up: a relay connected again, events of a
/// live subscription were dropped on the way to the ingress, a catch-up no
/// relay answered. The runtime's session listens (`resync_wanted`), runs
/// the catch-ups with a backoff of its own, and tells the others when it
/// does (`resync_due`): negentropy names what is missing, so one catch-up
/// covers whatever was lost.
pub struct Resync {
    wanted: watch::Sender<u64>,
    due: watch::Sender<u64>,
}

impl Default for Resync {
    fn default() -> Self {
        Self { wanted: watch::channel(0).0, due: watch::channel(0).0 }
    }
}

impl Resync {
    fn want(&self, why: &str) {
        let mut first = false;
        self.wanted.send_modify(|n| {
            first = *n == 0;
            *n += 1;
        });
        // Every call would flood the log while a lane is full.
        if first || self.wanted.borrow().is_power_of_two() {
            eprintln!("messenger relays: a catch-up is wanted: {why}");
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
    read: bool,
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
    /// Held here alone: the forwarder holds it weakly, so that the pool
    /// dropped drops the client, which closes its connections.
    client: Arc<Client>,
    /// Shared with the watch of the sockets (`ws::Sockets::watch`), which
    /// does nothing while it is on.
    silent: Arc<AtomicBool>,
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
    /// The events on their way to the stream (`Lane`).
    lane: Arc<Lane>,
    /// The live subscriptions, to ask again one a relay closed (`Live`).
    live: Arc<Live>,
    /// The call for a catch-up (`Resync`).
    resync: Arc<Resync>,
    /// Told of every change of the state of a relay (`until_connected_in`).
    monitor: nostr_sdk::monitor::Monitor,
    /// The watch of the sockets' life (`ws::Sockets::watch`): one per pool,
    /// ended with it or by `shutdown`.
    watch: AbortOnDrop<()>,
    /// How long a publish waits for its relays (`send_each`).
    patience: Patience,
}

/// Which relays of a scope a question goes to
/// ([`RelayPool::fetch_answered_by`]), by their address without its key.
#[derive(Clone, Copy, Debug)]
pub enum Pick<'a> {
    All,
    Only(&'a [String]),
    Except(&'a [String]),
}

/// What one question to the relays of a scope got
/// ([`RelayPool::fetch_answered_by`]).
#[derive(Clone, Debug, Default)]
pub struct Answered {
    /// The events, checked, each once.
    pub found: Vec<serde_json::Value>,
    /// The relays that answered to their end.
    pub answered: Vec<String>,
    /// What each relay that answered sent: the ids of its events, checked
    /// (an event two relays sent is in [`Self::found`] once and here under
    /// both).
    pub by: HashMap<String, Vec<String>>,
    /// The connected relays that did not, within the patience (or refused).
    pub silent: Vec<String>,
    /// The relays of the scope whose first try to connect has not ended
    /// yet: not asked, and their answer not known.
    pub pending: Vec<String>,
    /// The relays of the scope that tried and are not connected now (out
    /// of reach, or between two tries): not asked, and as silent as one
    /// that did not answer. A relay that fails is told to be «connecting»
    /// at each new try, which is held up to a minute and more, so that
    /// alone would make a relay out of reach a pending one for good (the
    /// third re-review of the branch, 1).
    pub down: Vec<String>,
}

/// How many changes of the state of the relays wait for a slow reader of
/// `until_connected_in` (one that missed some looks again anyway).
const STATUS_CHANGES: usize = 64;

/// How long a relay that dropped waits before it is tried again, by
/// nostr-sdk; the attempts of one outage wait longer, by the transport
/// (`crate::ws::OUTAGE_STEPS`).
use crate::ws::RETRY_INTERVAL;

/// What nostr-sdk waits for a connection: the transport's own patience,
/// after the turn the transport may hold an attempt of an outage for.
const CONNECT_TIMEOUT: Duration =
    Duration::from_secs(crate::ws::CONNECT_PATIENCE.as_secs() + crate::ws::MAX_HOLD.as_secs() + 5);

impl RelayPool {
    /// `signer` enables NIP-42 authentication and is required for relays
    /// that demand it. Without a signer the pool is read-only for such relays.
    pub fn new(signer: Option<Keys>) -> Self {
        Self::watched_by(signer, crate::ws::LIVENESS)
    }

    /// `new`, with the sockets watched by `liveness` (the tests' own).
    fn watched_by(signer: Option<Keys>, liveness: crate::ws::Liveness) -> Self {
        crate::ensure_crypto_provider();
        // Every relay is connected by the transport that asks which way the
        // relay is reached: directly, or through a bridge.
        let transport = crate::ws::BridgedTransport::default();
        let sockets = transport.sockets();
        let (lane, live, resync) = (Arc::<Lane>::default(), Arc::<Live>::default(), Arc::<Resync>::default());
        let admit = Admit { lane: lane.clone(), live: live.clone(), resync: resync.clone() };
        let monitor = nostr_sdk::monitor::Monitor::new(STATUS_CHANGES);
        let builder = Client::builder().websocket_transport(transport).admit_policy(admit).monitor(monitor.clone());
        let client = Arc::new(match signer {
            Some(keys) => builder.authenticator(SignerAuthenticator::new(keys)).build(),
            None => builder.build(),
        });
        let (tx, rx) = mpsc::channel(1024);
        let configured: Arc<Mutex<Vec<RelayConfig>>> = Arc::default();
        // A relay of the pool connected again, or for the first time after
        // another (not a peer's inbox relay, held for one message): a
        // catch-up brings what it said meanwhile or holds alone (audit
        // §4.4), the live subscriptions are only sent again.
        // The attempts of the relays of the pool are spaced out within an
        // outage; a peer's inbox relay is tried once, with its own patience.
        let of_pool = Arc::downgrade(&configured);
        sockets.space_out(Arc::new(move |relay: &str| {
            of_pool
                .upgrade()
                .is_some_and(|c| c.lock().unwrap().iter().any(|c| crate::ws::base_of(c.url.as_str()) == relay))
        }));
        let (of_pool, wants) = (Arc::downgrade(&configured), resync.clone());
        sockets.on_reconnect(Arc::new(move |relay: &str| {
            let Some(configured) = of_pool.upgrade() else { return };
            let ours = configured.lock().unwrap().iter().any(|c| crate::ws::base_of(c.url.as_str()) == relay);
            if ours {
                wants.want("a relay connected again, or after the first");
            }
        }));
        // A connection that stalls with its socket still up is closed in
        // about half a minute, not after two pings of nostr-sdk (55 s each).
        let silent = Arc::new(AtomicBool::new(false));
        let watch = AbortOnDrop(tokio::spawn(crate::ws::Sockets::watch(
            Arc::downgrade(&sockets),
            {
                let silent = silent.clone();
                move || silent.load(Ordering::Relaxed)
            },
            liveness,
        )));
        let pool = Self {
            client,
            silent,
            tx,
            rx: Mutex::new(Some(rx)),
            configured,
            access: broadcast::channel(ACCESS_SIGNALS).0,
            sockets,
            lane,
            live,
            resync,
            monitor,
            watch,
            patience: PUBLISH_PATIENCE,
        };
        pool.spawn_forwarder();
        pool
    }

    /// Changes each time the pool wants a catch-up (`Resync`): a relay of
    /// the pool connected again, events of a live subscription were dropped
    /// on the way to the ingress, or `want_resync` was called. Each call is
    /// a reader of its own; what came before it is seen.
    pub fn resync_wanted(&self) -> watch::Receiver<u64> {
        self.resync.wanted.subscribe()
    }

    /// Asks for a catch-up: a catch-up no relay answered, which must not
    /// count as done (audit §0 theme 1).
    pub fn want_resync(&self, why: &str) {
        self.resync.want(why);
    }

    /// Changes each time the session runs its catch-ups for a call of
    /// `resync_wanted` (`tell_resync_due`): whoever has a catch-up of its
    /// own (the groups) runs it then, with the session's backoff.
    pub fn resync_due(&self) -> watch::Receiver<u64> {
        self.resync.due.subscribe()
    }

    /// The session ran its catch-ups again: the readers of `resync_due`
    /// run theirs.
    pub fn tell_resync_due(&self) {
        self.resync.due.send_modify(|n| *n += 1);
    }

    /// Events dropped on the way to the ingress since the pool was made.
    pub fn events_dropped(&self) -> u64 {
        self.lane.dropped.load(Ordering::Relaxed)
    }

    /// The events of the lane go to the stream, waiting for the ingress as
    /// long as it takes (`Lane`).
    ///
    /// What a relay of a private server says of this device's access (a
    /// `CLOSED` or an `OK false` that refuses it, an `OK true`, an `EOSE`)
    /// goes to `access_signals`, when it changed: only relays of private
    /// servers, only these messages, so the home set costs nothing.
    ///
    /// A live subscription of ours that a relay closed is asked again
    /// (`on_closed`).
    fn spawn_forwarder(&self) {
        let mut stream = self.client.notifications();
        let (tx, lane) = (self.tx.clone(), self.lane.clone());
        tokio::spawn(async move {
            while let Some(raw) = lane.pop().await {
                if tx.send(raw).await.is_err() {
                    break;
                }
            }
        });
        let configured = self.configured.clone();
        let access = self.access.clone();
        let (lane, live, client) = (self.lane.clone(), self.live.clone(), Arc::downgrade(&self.client));
        let resync = self.resync.clone();
        tokio::spawn(async move {
            let mut told = AccessTold::default();
            while let Some(n) = stream.next().await {
                match n {
                    ClientNotification::Message { relay_url, message } => {
                        match &*message {
                            RelayMessage::Closed { subscription_id, message } => {
                                closed_live(&live, &client, &resync, &relay_url, subscription_id, message);
                            }
                            RelayMessage::EndOfStoredEvents(id) => live.answered(relay_url.as_str(), id.as_str()),
                            _ => {}
                        }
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
                        let Some(verdict) = verdict else { continue };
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
                                // Nobody listens (no session): the change
                                // is told to the next one.
                                if access.send(signal).is_ok() {
                                    told.last.insert(key, verdict);
                                }
                            }
                        }
                    }
                    ClientNotification::Shutdown => break,
                    _ => {}
                }
            }
            lane.close();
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
                .connect_timeout(CONNECT_TIMEOUT)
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
        let wanted: HashMap<String, (bool, bool)> = match (scope, channel_routes()) {
            (Scope::Channel { id }, Some(routes)) => {
                let of_channel: HashSet<String> = (routes.relays)(id).iter().map(|u| u.as_str().to_string()).collect();
                self.configured()
                    .into_iter()
                    .filter(|c| of_channel.contains(c.url.as_str()))
                    .map(|c| (c.url.as_str().to_string(), (c.write, c.read)))
                    .collect()
            }
            _ => {
                let server = server_of(scope);
                self.configured()
                    .into_iter()
                    .filter(|c| c.server_id.as_deref() == server)
                    .map(|c| (c.url.as_str().to_string(), (c.write, c.read)))
                    .collect()
            }
        };
        self.client
            .relays()
            .await
            .into_iter()
            .filter_map(|(address, relay)| {
                let (write, read) = *wanted.get(to_core_url(&address).as_str())?;
                Some(Member { address, relay, write, read })
            })
            .collect()
    }

    /// The relays of `scope` that may be read, connected or not, as an
    /// [`Ack`] of a catch-up names them: a catch-up all of them answered
    /// left nothing of the scope unasked.
    pub async fn readable_in(&self, scope: &Scope) -> Vec<RelayUrl> {
        self.members(scope).await.iter().filter(|m| m.read).map(|m| to_core_url(&m.address)).collect()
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

    /// Until a relay of `scope` is connected: at once when one is, else
    /// when a relay's state changes so (no polling). Never in silent mode,
    /// nor while nothing connects: a caller bounds it.
    pub async fn until_connected_in(&self, scope: &Scope) {
        let mut changes = self.monitor.subscribe();
        loop {
            if !self.is_silent() && self.connected_in(scope).await > 0 {
                return;
            }
            match changes.recv().await {
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return std::future::pending().await,
            }
        }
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
    /// At once, unless the attempts went at once less than
    /// `ws::QUICK_GAP` ago (a network that flaps): then each relay waits
    /// its turn of the outage.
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
        self.watch.0.abort();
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


/// How long a relay not yet known to speak Negentropy may take to answer
/// the first Negentropy message before we fall back to a plain REQ.
const NEGENTROPY_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// The same for a relay known to speak it (`NEGENTROPY_SPOKEN`): a slow
/// link is waited for, as no plain REQ stands in for it. Past vrelay's own
/// wait: a sync that finds no turn of its store within `read_wait_ms`
/// (20 s) is given up there with a `NEG-ERR`, which asks for the plain REQ
/// (`Synced::Refused`); cut before that, the run would count as cut and
/// the relay as not answered, the REQ never sent.
const NEGENTROPY_KNOWN_TIMEOUT: Duration = Duration::from_secs(25);

/// The relays, by their base url (no key), on which a Negentropy run of
/// this process went through: they speak NIP-77, and a run of theirs that
/// fails was cut by the link or by time, not refused. One for the process,
/// as [`CHANNEL_ROUTES`] is: a relay does not stop speaking it because the
/// host made the pool anew. A relay that says it does not speak it (a
/// NOTICE nostr-sdk reads so, a message it cannot read) is taken off.
static NEGENTROPY_SPOKEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn negentropy_spoken(relay: &str) -> bool {
    NEGENTROPY_SPOKEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(relay)
}

fn mark_negentropy(relay: &str, spoken: bool) {
    let mut set = NEGENTROPY_SPOKEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if spoken {
        set.insert(relay.to_string());
    } else {
        set.remove(relay);
    }
}
/// How long a plain-REQ history fetch may take per call.
const HISTORY_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for a peer's inbox relay that is not in the pool.
const EPHEMERAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// At most this many foreign inbox relays are tried per message.
const MAX_EPHEMERAL_RELAYS: usize = 3;

/// How long a publish still waits for the other relays once one took the
/// event ([`RelayPool::send_each`]): a healthy second relay gets into the
/// ack, a stalled one no longer holds the sender for its whole timeout.
const PUBLISH_GRACE: Duration = Duration::from_millis(1500);

/// How long a publish waits for each relay: nostr-sdk's own patience of a
/// `send_event` (the relay's `OK`; a login the relay asks for with
/// `auth-required:`, after which the event goes once more), and the grace
/// after the first acceptance. The tests set their own.
#[derive(Clone, Copy, Debug)]
struct Patience {
    ok: Duration,
    auth: Duration,
    grace: Duration,
}

const PUBLISH_PATIENCE: Patience = Patience { ok: Duration::from_secs(10), auth: Duration::from_secs(10), grace: PUBLISH_GRACE };

/// When a publish to several relays returns ([`RelayPool::send_each`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// When every relay answered, or `grace` after the first that took it.
    Quorum,
    /// When every relay answered or ran out of time.
    All,
}

/// The send of each relay of a publish, by its address, with the task
/// that runs it: still running when the relay had not answered.
type Sends = Vec<(nostr_sdk::prelude::RelayUrl, tokio::task::JoinHandle<()>)>;

impl RelayPool {
    /// History catch-up. Per connected relay of `scope`: Negentropy against
    /// `local`; when the relay does not speak NIP-77, or refuses this run
    /// (`NEG-ERR`: vrelay asks for a REQ so when a sync is too big or waited
    /// too long), a plain REQ with the same filter. A relay known to speak
    /// it (`NEGENTROPY_SPOKEN`) whose run was cut by time or by the link
    /// gets no REQ in its stead: on a slow link that REQ is the whole
    /// window again, up to the relay's limit of an answer, the very load
    /// that made the run fail; the relay counts as not answered. A relay
    /// not known so is probed for `NEGENTROPY_PROBE_TIMEOUT`, then asked by
    /// the REQ, as before. Everything found is pushed onto the event stream
    /// with `EventSource::Sync`, waiting for the ingress as long as it takes.
    ///
    /// Returns the relays that answered — Negentropy carried through and
    /// every event it named was handed over, or the REQ answered as `ask`
    /// judges it (events, EOSE or a clean CLOSED; not a timeout, not a link
    /// dropped under it) — and, with the reason, the connected relays that
    /// were asked and did not (a run cut, events named and not had, a REQ
    /// with no answer). A relay of the scope that was not connected was not
    /// asked and is in neither list. An empty first list is no catch-up:
    /// the caller must not count it as done. A non-empty second one is a
    /// catch-up that may lack what only those relays hold: the DM catch-up
    /// and the history of the groups ask again after a pause, a bounded
    /// number of times, before they move their cursor
    /// (`session::catch_up_once`, `GroupsDriver::history_run` in the
    /// runtime).
    ///
    /// A channel's scope with its routes is fetched by the REQ while the
    /// channels give no set of their own (`local` empty), and reconciled
    /// against the set they give, its events to their sink.
    async fn reconcile(&self, scope: &Scope, filter: Filter, local: Vec<messenger_core::SyncItem>) -> Result<(Vec<RelayUrl>, Vec<(RelayUrl, String)>)> {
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
        let mut answered = Vec::new();
        let mut unanswered = Vec::new();
        let mut any_relay = false;
        let sink = self.sink_of(scope);
        // A channel's events are fetched rather than reconciled while the
        // channels give no set of their own to reconcile against.
        let fetched = matches!(scope, Scope::Channel { .. }) && channel_routes().is_some() && local.is_empty();
        for Member { address: url, relay, .. } in self.members(scope).await {
            if relay.status() != nostr_sdk::relay::RelayStatus::Connected {
                continue;
            }
            any_relay = true;
            let base = to_core_url(&url);
            let source = EventSource::Sync { url: base.clone() };
            let spoken = negentropy_spoken(base.as_str());
            let opts = SyncOptions::default().direction(SyncDirection::Down).initial_timeout(if spoken {
                NEGENTROPY_KNOWN_TIMEOUT
            } else {
                NEGENTROPY_PROBE_TIMEOUT
            });
            let synced = if fetched {
                Synced::Refused
            } else {
                sync_down(&relay, &filter, items.clone(), opts, &known, &source, &sink).await
            };
            match &synced {
                Synced::Done | Synced::Short => mark_negentropy(base.as_str(), true),
                Synced::Unspoken => mark_negentropy(base.as_str(), false),
                Synced::Refused | Synced::Cut => {}
            }
            let events = match synced {
                Synced::Done => {
                    answered.push(base);
                    continue;
                }
                Synced::Short => {
                    unanswered.push((base, "events it named were not had".to_string()));
                    continue;
                }
                Synced::Cut if spoken => {
                    eprintln!("messenger relays: the catch-up with {} was cut (time or link); tried again later, no plain REQ", base.as_str());
                    unanswered.push((base, "the reconciliation was cut".to_string()));
                    continue;
                }
                Synced::Cut | Synced::Refused | Synced::Unspoken => {
                    let Some(events) = ask(&relay, filter.clone(), HISTORY_FETCH_TIMEOUT).await else {
                        unanswered.push((base, "no answer to the request".to_string()));
                        continue;
                    };
                    events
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
        Ok((answered, unanswered))
    }

    /// The relays of `scope` that are connected and accept writes, by
    /// their address.
    async fn connected_write_targets(&self, scope: &Scope) -> Result<Vec<(nostr_sdk::prelude::RelayUrl, Relay)>> {
        let targets: Vec<_> = self
            .members(scope)
            .await
            .into_iter()
            .filter(|m| m.connected() && m.write)
            .map(|m| (m.address, m.relay))
            .collect();
        if targets.is_empty() {
            return Err(none_connected(scope));
        }
        Ok(targets)
    }

    /// `ev` to each of `targets` on its own, all at once, each as nostr-sdk's
    /// `Client::send_event` sends it (the relay's `OK` waited for
    /// `patience.ok`; on `auth-required:` the login waited for
    /// `patience.auth` and the event sent once more), not into the client's
    /// store (see `publish`).
    ///
    /// Returns when every relay answered (or ran out of its time), or, by
    /// `Wait::Quorum`, `patience.grace` after the first relay took it: a
    /// relay that took it is in `accepted_by`, one that refused it or ran
    /// out of time in `rejected_by`, one that had not answered by then in
    /// neither (the event is on its way to it; whether it took it is not
    /// known). So an event no relay took is never reported taken: without
    /// an acceptance the publish waits for every answer, as it did before.
    ///
    /// The send of a relay that had not answered goes on, on a task of its
    /// own, to its end (its `OK`, its login and second try, its time): what
    /// the relay says then is seen by the forwarder as any `OK` is (the
    /// access of a private server), and nothing waits for it. The pool's
    /// list of relays is not locked here: each send holds its relay's
    /// handle, not the lock nostr-sdk's own `send_event` holds for its
    /// whole wait, which kept every `add_relay` and, behind it, every read
    /// of the list (`members`, `status`, a subscribe) waiting.
    async fn send_each(&self, targets: Vec<(nostr_sdk::prelude::RelayUrl, Relay)>, ev: &Event, wait: Wait) -> (Ack, Sends) {
        let patience = self.patience;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut sends: Sends = Vec::with_capacity(targets.len());
        let mut seen: HashSet<nostr_sdk::prelude::RelayUrl> = HashSet::new();
        for (address, relay) in targets {
            if !seen.insert(address.clone()) {
                continue;
            }
            let (tx, ev, of) = (tx.clone(), ev.clone(), address.clone());
            let send = tokio::spawn(async move {
                let res = relay.send_event(&ev).ok_timeout(patience.ok).authentication_timeout(patience.auth).await;
                let _ = tx.send((of, res.map(|_| ()).map_err(|e| e.to_string())));
            });
            sends.push((address, send));
        }
        drop(tx);
        let (mut accepted_by, mut rejected_by) = (Vec::new(), Vec::new());
        let mut until: Option<tokio::time::Instant> = None;
        loop {
            let next = match until {
                Some(at) => match tokio::time::timeout_at(at, rx.recv()).await {
                    Ok(next) => next,
                    Err(_) => break,
                },
                None => rx.recv().await,
            };
            // Every send ended.
            let Some((address, res)) = next else { break };
            match res {
                Ok(()) => {
                    accepted_by.push(to_core_url(&address));
                    if wait == Wait::Quorum && until.is_none() {
                        until = Some(tokio::time::Instant::now() + patience.grace);
                    }
                }
                Err(why) => rejected_by.push((to_core_url(&address), why)),
            }
        }
        (Ack { accepted_by, rejected_by }, sends)
    }

    /// Deliver to a peer: their inbox relays when we know them (relays of
    /// ours are used directly, foreign ones through a short-lived
    /// connection), otherwise every write relay of the home set. It returns
    /// as `send_each` by `Wait::Quorum` does.
    ///
    /// The foreign relays are added to the pool one by one (the pool's lock
    /// for a moment each, no network under it) and connected all at once,
    /// each on its own handle, so the pool's list is not locked while they
    /// connect. One that does not connect leaves the pool at once; one that
    /// does, when its send ended, which may be after this returned.
    async fn publish_to_inbox(&self, ev: &Event, hints: &[RelayUrl]) -> Result<Ack> {
        // Pool relays by their core url: how to address them.
        let pool: HashMap<String, (nostr_sdk::prelude::RelayUrl, Relay)> = self
            .client
            .relays()
            .await
            .into_iter()
            .map(|(url, relay)| (to_core_url(&url).as_str().to_string(), (url, relay)))
            .collect();
        let mut targets: Vec<(nostr_sdk::prelude::RelayUrl, Relay)> = Vec::new();
        let mut ephemeral: Vec<String> = Vec::new();
        for h in hints {
            match pool.get(h.as_str()) {
                // Relays that are not connected right now are left out:
                // waiting for them would hold the message back for their
                // whole timeout. The outbox retries when nothing accepted.
                Some((address, relay)) if relay.status() == nostr_sdk::relay::RelayStatus::Connected => {
                    targets.push((address.clone(), relay.clone()))
                }
                Some(_) => {}
                None if ephemeral.len() < MAX_EPHEMERAL_RELAYS && !ephemeral.iter().any(|e| e == h.as_str()) => {
                    ephemeral.push(h.as_str().to_string())
                }
                None => {}
            }
        }
        let mut added: Vec<Relay> = Vec::new();
        for url in &ephemeral {
            if self.client.add_relay(url.as_str()).await.is_ok() {
                if let Ok(Some(relay)) = self.client.relay(url.as_str()).await {
                    added.push(relay);
                }
            }
        }
        let connected = futures_util::future::join_all(
            added.iter().map(|relay| async move { relay.try_connect().timeout(EPHEMERAL_CONNECT_TIMEOUT).await.is_ok() }),
        )
        .await;
        let mut sending: Vec<String> = Vec::new();
        for (relay, ok) in added.into_iter().zip(connected) {
            let base = to_core_url(relay.url()).as_str().to_string();
            if ok {
                sending.push(base);
                targets.push((relay.url().clone(), relay));
            } else {
                let _ = self.client.remove_relay(relay.url()).await;
            }
        }
        // Added, not found again (removed meanwhile by a publish of the
        // same relay): taken away too, as before.
        for url in ephemeral.iter().filter(|u| !sending.contains(u)) {
            let _ = self.client.remove_relay(url.as_str()).await;
        }
        if targets.is_empty() {
            targets = self.connected_write_targets(&Scope::Own).await.unwrap_or_default();
        }
        if targets.is_empty() {
            return Err(MessengerError::Transport("no relay connected".into()));
        }
        let (ack, sends) = self.send_each(targets, ev, Wait::Quorum).await;
        if sending.is_empty() {
            return Ok(ack);
        }
        // A foreign relay leaves the pool when its send ended: at once when
        // it answered, else on a task when it does.
        let answered = |base: &str| {
            ack.accepted_by.iter().any(|u| u.as_str() == base) || ack.rejected_by.iter().any(|(u, _)| u.as_str() == base)
        };
        let mut waiting = Vec::new();
        for (address, send) in sends {
            let base = to_core_url(&address).as_str().to_string();
            if !sending.contains(&base) {
                continue;
            }
            if answered(&base) {
                let _ = send.await;
                let _ = self.client.remove_relay(&address).await;
            } else {
                waiting.push((address, send));
            }
        }
        if !waiting.is_empty() {
            let client = Arc::downgrade(&self.client);
            tokio::spawn(async move {
                for (address, send) in waiting {
                    let _ = send.await;
                    if let Some(client) = client.upgrade() {
                        let _ = client.remove_relay(&address).await;
                    }
                }
            });
        }
        Ok(ack)
    }
}

/// How a relay of the pool stands for a sender that waits for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayLink {
    Connected,
    /// Not yet tried, or on its first way.
    Connecting,
    /// A try ended without a connection (or the relay is shut): it may be
    /// on a later try now.
    Down,
}

impl RelayPool {
    /// Every relay of the pool, by its address, and how it stands now.
    pub async fn links(&self) -> Vec<(String, RelayLink)> {
        use nostr_sdk::relay::RelayStatus;
        self.client
            .relays()
            .await
            .iter()
            .map(|(url, relay)| {
                let status = relay.status();
                // A try that is on its way counts as an attempt already: a
                // relay on its second try failed its first.
                let stats = relay.stats();
                let on_its_way = usize::from(status == RelayStatus::Connecting);
                let failed_before = stats.attempts() > stats.success() + on_its_way;
                let link = match status {
                    RelayStatus::Connected => RelayLink::Connected,
                    RelayStatus::Disconnected | RelayStatus::Terminated | RelayStatus::Banned | RelayStatus::Shutdown => {
                        RelayLink::Down
                    }
                    _ if failed_before => RelayLink::Down,
                    RelayStatus::Initialized | RelayStatus::Pending | RelayStatus::Connecting | RelayStatus::Sleeping => {
                        RelayLink::Connecting
                    }
                };
                (url.to_string(), link)
            })
            .collect()
    }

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

impl RelayPool {
    /// Whether the relays of `scope` answered the live subscription `id`
    /// as it stands now, to its end (EOSE): every connected one, or at
    /// least one once `patience` has passed since the request was made.
    /// What such a subscription did not bring by then is not there, and
    /// what comes later comes with it: a caller that would ask the same
    /// of the relays again need not. `false` for a subscription not held,
    /// one sent again and not answered yet, or without a connected relay.
    pub async fn live_answered(&self, id: &messenger_core::SubId, scope: &Scope, patience: Duration) -> bool {
        let connected: Vec<String> =
            self.members(scope).await.iter().filter(|m| m.connected()).map(|m| m.address.as_str().to_string()).collect();
        self.live.answered_by(&id.0, &connected, patience)
    }

    /// [`Self::fetch`] for a caller who must know that "nothing" was said:
    /// one REQ to every connected relay of `scope`, and only what a relay
    /// answered to its end (EOSE) counts. The events found, each checked,
    /// as JSON, and how many relays answered; none connected or none
    /// answering within `patience` is an error, never an empty answer
    /// (the turning on of the post-quantum protection creates nothing
    /// blind, internal/messenger-wire.md §2a).
    pub async fn fetch_answered(
        &self,
        filter: &messenger_core::outbound::Filter,
        scope: &Scope,
        patience: Duration,
    ) -> Result<(Vec<serde_json::Value>, Vec<RelayUrl>)> {
        let a = self.fetch_answered_by(filter, scope, patience, Pick::All).await?;
        if a.answered.is_empty() {
            return Err(MessengerError::Transport("no relay answered".into()));
        }
        Ok((a.found, a.answered.iter().filter_map(|u| RelayUrl::parse(u)).collect()))
    }

    /// [`Self::fetch_answered`] that says how many relays were asked too:
    /// for a caller to whom «nothing» is an answer only when every
    /// connected relay of the scope gave it (an empty answer of one relay
    /// while another, slower one holds the event is no «none»).
    pub async fn fetch_answered_of(
        &self,
        filter: &messenger_core::outbound::Filter,
        scope: &Scope,
        patience: Duration,
    ) -> Result<(Vec<serde_json::Value>, usize, usize)> {
        let a = self.fetch_answered_by(filter, scope, patience, Pick::All).await?;
        if a.answered.is_empty() {
            return Err(MessengerError::Transport("no relay answered".into()));
        }
        let asked = a.answered.len() + a.silent.len();
        Ok((a.found, a.answered.len(), asked))
    }

    /// The relays of `scope` as [`Self::fetch_answered_by`] names them,
    /// connected or not.
    pub async fn names_in(&self, scope: &Scope) -> Vec<String> {
        self.members(scope).await.iter().map(|m| crate::ws::base_of(m.address.as_str())).collect()
    }

    /// [`Self::names_in`], the connected ones only.
    pub async fn connected_names_in(&self, scope: &Scope) -> Vec<String> {
        self.members(scope).await.iter().filter(|m| m.connected()).map(|m| crate::ws::base_of(m.address.as_str())).collect()
    }

    /// [`Self::names_in`], those that may be written to only: what
    /// [`Self::publish_only`] can reach.
    pub async fn writable_names_in(&self, scope: &Scope) -> Vec<String> {
        self.members(scope).await.iter().filter(|m| m.write).map(|m| crate::ws::base_of(m.address.as_str())).collect()
    }

    /// One question to the connected relays of `scope` that `pick` takes,
    /// each answering to its end or
    /// not within `patience`: what came, checked and each once, and which
    /// relays answered and which did not; besides, the relays of the scope
    /// whose first try has not ended (`pending`) and those not connected
    /// after one (`down`). Relays by their
    /// address without its key (`ws::base_of`). An error when none of
    /// them is connected, or in silent mode; never for silence.
    pub async fn fetch_answered_by(
        &self,
        filter: &messenger_core::outbound::Filter,
        scope: &Scope,
        patience: Duration,
        pick: Pick<'_>,
    ) -> Result<Answered> {
        self.guard_send()?;
        let f = Self::parse_filter(filter)?;
        let base = |m: &Member| crate::ws::base_of(m.address.as_str());
        let all: Vec<Member> = self
            .members(scope)
            .await
            .into_iter()
            .filter(|m| match pick {
                Pick::All => true,
                Pick::Only(o) => o.contains(&base(m)),
                Pick::Except(o) => !o.contains(&base(m)),
            })
            .collect();
        // Each relay's state and tries read once, and sorted from them
        // (the fourth re-review of the branch, F9).
        let (mut members, mut pending, mut down) = (Vec::new(), Vec::new(), Vec::new());
        for m in all {
            use nostr_sdk::relay::RelayStatus as S;
            let (status, stats) = (m.relay.status(), m.relay.stats());
            let first_try = match status {
                S::Initialized | S::Pending => true,
                S::Connecting => stats.attempts() <= 1 && stats.success() == 0,
                _ => false,
            };
            if status == S::Connected {
                members.push(m);
            } else if first_try {
                pending.push(base(&m));
            } else {
                down.push(base(&m));
            }
        }
        if members.is_empty() {
            return Err(none_connected(scope));
        }
        let asks = members.iter().map(|m| ask(&m.relay, f.clone(), patience));
        let mut out = Answered { pending, down, ..Default::default() };
        let mut seen: HashSet<String> = HashSet::new();
        for (m, events) in members.iter().zip(futures_util::future::join_all(asks).await) {
            let Some(events) = events else {
                out.silent.push(base(m));
                continue;
            };
            out.answered.push(base(m));
            let sent = out.by.entry(base(m)).or_default();
            for ev in events.into_iter().filter(|ev| ev.verify().is_ok()) {
                sent.push(ev.id.to_hex());
                if seen.insert(ev.id.to_hex()) {
                    if let Ok(json) = serde_json::to_value(&ev) {
                        out.found.push(json);
                    }
                }
            }
        }
        Ok(out)
    }

    /// `event` to the connected relays of `scope` that may be written to
    /// and whose address is among `only` (as `fetch_answered_by` names
    /// them): a record that must not reach a relay whose answer is not
    /// known. An error when none of them is connected.
    ///
    /// Every relay's answer is waited for (`Wait::All`): the caller keeps
    /// count of each relay that took the record or refused it, and nobody
    /// waits on it for a message to leave. The pool's list is not locked
    /// meanwhile (`send_each`).
    pub async fn publish_only(&self, scope: &Scope, event: &messenger_core::outbound::WireEvent, only: &[String]) -> Result<Ack> {
        self.guard_send()?;
        let ev = Self::parse_event(&event.json)?;
        let targets: Vec<_> = self
            .members(scope)
            .await
            .into_iter()
            .filter(|m| m.write && m.connected() && only.contains(&crate::ws::base_of(m.address.as_str())))
            .map(|m| (m.address, m.relay))
            .collect();
        if targets.is_empty() {
            return Err(none_connected(scope));
        }
        Ok(self.send_each(targets, &ev, Wait::All).await.0)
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

/// How a Negentropy catch-up with one relay ended (`sync_down`).
#[derive(Debug, PartialEq, Eq)]
enum Synced {
    /// Reconciled, and every event it named handed over.
    Done,
    /// Reconciled, but events it named could not be had: no answer, and no
    /// plain REQ in its stead, which a relay cuts at its limit.
    Short,
    /// The relay says it does not speak NIP-77 (a NOTICE nostr-sdk reads
    /// so), or speaks it in a way nostr-sdk cannot read: a plain REQ in its
    /// stead, and it is no longer known to speak it.
    Unspoken,
    /// The relay refused this run (`NEG-ERR`, or a CLOSED of the run): a
    /// plain REQ in its stead, as vrelay asks of a sync too big for it.
    Refused,
    /// No answer in time, or the link dropped under the run: a plain REQ
    /// only to a relay not known to speak NIP-77 (the probe).
    Cut,
}

/// How a Negentropy run that failed failed, by the kind of nostr-sdk's
/// error (`relay/api/sync.rs`): `negentropy_not_supported` is
/// `Unsupported`; a NEG-ERR is `Rejected` (`relay_msg`); a message of an
/// old or other protocol (`UnsupportedProtocolVersion`,
/// `unknown_negentropy_error`, hex or frames it cannot read) is
/// `Protocol`; the wait for the first answer or between two (`timeout`),
/// a link that dropped (`not_connected`, a `State`), a lagging reader
/// (`Other`) are the link's.
fn failed_run(kind: nostr_sdk::error::ErrorKind) -> Synced {
    use nostr_sdk::error::ErrorKind as K;
    match kind {
        K::Unsupported | K::Protocol => Synced::Unspoken,
        K::Rejected => Synced::Refused,
        _ => Synced::Cut,
    }
}

/// How many ids one REQ asks for, when the events Negentropy named are
/// fetched again: under the limit of a REQ's answer of every relay.
const IDS_PER_ASK: usize = 400;
/// How long the events of a finished reconciliation may still be on their
/// way from the relay's notifications, before the ones missing are fetched.
const SYNC_TAIL: Duration = Duration::from_millis(500);

/// Negentropy with one relay, its events handed to `sink` here, as they
/// come. nostr-sdk fetches what the reconciliation names by REQs of ids and
/// keeps nothing (the client has no database): the events are read from
/// the relay's own notifications, taken before the reconciliation starts
/// and read on a task of their own so that a busy ingress never holds them
/// back; the reconciliation runs on a task of its own too, so that it is
/// never starved while `sink` waits. An event counts as the catch-up's
/// when it came for no live subscription and matches `filter`; what the
/// reconciliation named and was not read so (a reader that fell behind) is
/// fetched by its ids.
async fn sync_down(
    relay: &Relay,
    filter: &Filter,
    items: Vec<(nostr_sdk::prelude::EventId, nostr_sdk::prelude::Timestamp)>,
    opts: SyncOptions,
    known: &HashSet<String>,
    source: &EventSource,
    sink: &Sink,
) -> Synced {
    let live: HashSet<SubscriptionId> = relay.subscriptions().await.into_keys().collect();
    let (found_tx, mut found) = mpsc::unbounded_channel::<Event>();
    let mut notes = relay.notifications();
    let wanted = filter.clone();
    let _gather = AbortOnDrop(tokio::spawn(async move {
        while let Some(note) = notes.next().await {
            let RelayNotification::Message { message } = note else { continue };
            let RelayMessage::Event { subscription_id, event } = *message else { continue };
            if !live.contains(subscription_id.as_ref())
                && wanted.match_event(&event, MatchEventOptions::new())
                && found_tx.send(event.into_owned()).is_err()
            {
                return;
            }
        }
    }));
    let run = {
        let (relay, filter) = (relay.clone(), filter.clone());
        AbortOnDrop(tokio::spawn(async move { relay.sync(filter).items(items).opts(opts).await }))
    };
    let mut handed: HashSet<nostr_sdk::prelude::EventId> = HashSet::new();
    let hand = |ev: Event, handed: &mut HashSet<nostr_sdk::prelude::EventId>| {
        let fresh = handed.insert(ev.id) && !known.contains(&ev.id.to_hex());
        let raw = fresh.then(|| to_raw(&ev, source.clone())).flatten();
        async move {
            if let Some(raw) = raw {
                sink.send(raw).await;
            }
        }
    };
    let mut run = run;
    let summary = loop {
        tokio::select! {
            done = &mut run.0 => break done,
            Some(ev) = found.recv() => hand(ev, &mut handed).await,
        }
    };
    let summary = match summary {
        Ok(Ok(summary)) => summary,
        Ok(Err(e)) => return failed_run(e.kind()),
        // The task of the run ended without an answer (aborted, panicked).
        Err(_) => return Synced::Cut,
    };
    // What the relay holds that this device does not, by the run's own
    // word (`remote`), and what the run saw come (`received`): a run may
    // end before all it named came. nostr-sdk asks its batches under one
    // id, and a relay that answers a CLOSE with `CLOSED` (nostr-sdk's own
    // local relay; vrelay and strfry do not) ends the run at its second
    // batch: the rest is waited for a moment, then asked by its ids.
    let need: HashSet<nostr_sdk::prelude::EventId> = summary.remote.iter().chain(summary.received.iter()).copied().collect();
    let missing = |handed: &HashSet<nostr_sdk::prelude::EventId>| {
        need.iter().filter(|id| !handed.contains(*id) && !known.contains(&id.to_hex())).count()
    };
    while missing(&handed) > 0 {
        match tokio::time::timeout(SYNC_TAIL, found.recv()).await {
            Ok(Some(ev)) => hand(ev, &mut handed).await,
            _ => break,
        }
    }
    let rest: Vec<nostr_sdk::prelude::EventId> =
        need.iter().filter(|id| !handed.contains(*id) && !known.contains(&id.to_hex())).copied().collect();
    if !rest.is_empty() {
        eprintln!("messenger relays: {} events of a catch-up were not read as they came; fetched by their ids", rest.len());
    }
    for ids in rest.chunks(IDS_PER_ASK) {
        let Some(events) = ask(relay, Filter::new().ids(ids.iter().copied()), HISTORY_FETCH_TIMEOUT).await else {
            return Synced::Short;
        };
        for ev in events {
            hand(ev, &mut handed).await;
        }
    }
    if rest.iter().any(|id| !handed.contains(id)) {
        return Synced::Short;
    }
    Synced::Done
}

/// A task that ends with its handle.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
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

/// A `CLOSED` that `relay_url` sent: when it closed a live subscription of
/// ours for a reason that passes (`on_closed`), the same request goes to
/// that relay again after the wait, with the filter the subscription holds
/// then; not when it was replaced or let go meanwhile, nor once the pool is
/// gone. Every closure of one of ours is logged.
///
/// Once asked again, a catch-up is called for (`Resync`): what the relay
/// took while the subscription was closed came on no subscription, and a
/// live request asks for nothing stored (the inbox's `limit: 0`), so only
/// a catch-up brings it. Not for a subscription of the channels, whose
/// catch-ups are their module's.
fn closed_live(
    live: &Arc<Live>,
    client: &Weak<Client>,
    resync: &Arc<Resync>,
    relay_url: &nostr::types::url::RelayUrl,
    id: &SubscriptionId,
    why: &str,
) {
    let Some(version) = live.version(id.as_str()) else { return };
    let relay = to_core_url(relay_url);
    let before = live.closed_once_more(relay_url.as_str(), id.as_str());
    let wait = match on_closed(why, before) {
        OnClosed::Reask(wait) => wait,
        OnClosed::Leave => return,
        OnClosed::GiveUp => {
            eprintln!("messenger relays: {} closed «{id}» for good: {why}", relay.as_str());
            return;
        }
    };
    eprintln!("messenger relays: {} closed «{id}» ({why}); asked again in {} s", relay.as_str(), wait.as_secs());
    let (live, client, relay_url, id) = (live.clone(), client.clone(), relay_url.clone(), id.clone());
    let resync = (!id.as_str().starts_with(CHANNEL_SUB_PREFIX)).then(|| resync.clone());
    tokio::spawn(async move {
        let mut wait = wait;
        let mut tries = before;
        loop {
            tokio::time::sleep(wait).await;
            let Some(filter) = live.filter_of(id.as_str(), version) else { return };
            let Some(client) = client.upgrade() else { return };
            let Ok(Some(relay)) = client.relay(&relay_url).await else { return };
            drop(client);
            // `rate-limited:` leaves the subscription with nostr-sdk, marked
            // closed: the REQ alone, under the id it holds. Any other
            // closure took it: registered anew.
            let sent = if relay.subscription(&id).await.is_some() {
                relay.send_msg(ClientMessage::req(id.clone(), vec![filter])).await.map(|_| ())
            } else {
                relay.subscribe(vec![filter]).with_id(id.clone()).await.map(|_| ())
            };
            match sent {
                Ok(()) => {
                    if let Some(resync) = resync {
                        resync.want("a live subscription a relay closed was asked again");
                    }
                    return;
                }
                // Not connected: asked again later, and the connection made
                // anew sends what nostr-sdk holds.
                Err(_) => {
                    tries = tries.saturating_add(1);
                    wait = CLOSED_BACKOFF[(tries as usize).min(CLOSED_BACKOFF.len() - 1)];
                }
            }
        }
    });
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

/// The name of a relay as [`RelayPool::fetch_answered_by`] gives it (its
/// address without its key), for an address of an [`Ack`].
pub fn relay_name(url: &str) -> String {
    crate::ws::base_of(url)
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
                let members = self.members(&scope).await;
                let connected: Vec<String> = members.iter().filter(|m| m.connected()).map(|m| m.address.as_str().to_string()).collect();
                let targets: Vec<(nostr_sdk::prelude::RelayUrl, Vec<Filter>)> =
                    members.into_iter().map(|m| (m.address, vec![f.clone()])).collect();
                if targets.is_empty() {
                    return Err(none_connected(&scope));
                }
                // Kept before the REQ goes, so that a CLOSED at once finds it.
                self.live.put(id.as_str(), f.clone(), &connected);
                let out = self
                    .client
                    .subscribe(ReqTarget::manual(targets))
                    .with_id(id)
                    .await
                    .map_err(|e| MessengerError::Transport(e.to_string()))?;
                Ok(ack_from(&out))
            }
            Outbound::Unsubscribe { id } => {
                self.live.remove(&id.0);
                // Unsubscribing from a relay that already dropped the
                // subscription is not an error worth surfacing.
                let _ = self.client.unsubscribe(&SubscriptionId::new(id.0)).await;
                Ok(Ack { accepted_by: vec![], rejected_by: vec![] })
            }
            Outbound::Sync { scope, filter, local } => {
                let f = Self::parse_filter(&filter)?;
                // Who answered: the caller tells a relay with nothing from
                // a link that died under a «connected» status; and who was
                // asked and did not: a catch-up that may lack what they hold.
                let (answered, unanswered) = self.reconcile(&scope, f, local).await?;
                Ok(Ack { accepted_by: answered, rejected_by: unanswered })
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
    /// To the connected write relays of `scope`, and to no other. Returns
    /// as `send_each` by `Wait::Quorum` does: when every relay answered,
    /// or `PUBLISH_GRACE` after the first one took it.
    async fn publish(&self, scope: &Scope, event: &messenger_core::outbound::WireEvent) -> Result<Ack> {
        let ev = Self::parse_event(&event.json)?;
        let targets = self.connected_write_targets(scope).await?;
        // Not into the client's store (`send_each` never puts it there): an
        // event found there is not told again, so our own copy coming back
        // on our subscription would never reach ingress and be fetched
        // again by every new session.
        Ok(self.send_each(targets, &ev, Wait::Quorum).await.0)
    }

    /// `event` to the connected write relays of `scope`, every answer
    /// waited for (`Wait::All`): for a caller that must know of each relay
    /// whether it took the event and sends it again to those that did not
    /// (a record that has to be on every relay), not for a message that
    /// someone waits to see leave.
    pub async fn publish_all(&self, scope: &Scope, event: &messenger_core::outbound::WireEvent) -> Result<Ack> {
        self.guard_send()?;
        let ev = Self::parse_event(&event.json)?;
        let targets = self.connected_write_targets(scope).await?;
        Ok(self.send_each(targets, &ev, Wait::All).await.0)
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

    /// A live subscription the relay answered to its end is known as
    /// answered, and again after it was sent anew; one not held never is.
    #[tokio::test]
    async fn a_live_subscription_is_known_as_answered_once_the_relay_said_so() {
        let (_relay, url) = local_relay().await;
        let alice = Keys::generate();
        let pool = RelayPool::new(Some(alice.clone()));
        let long = Duration::from_secs(3600);
        let id = SubId("answered".into());
        assert!(!pool.live_answered(&id, &Scope::Own, Duration::ZERO).await, "no relay, no subscription");
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        for _ in 0..50 {
            if pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!pool.live_answered(&id, &Scope::Own, Duration::ZERO).await, "not asked");
        let filter = || CoreFilter(serde_json::json!({ "kinds": [10390], "authors": [alice.public_key().to_hex()] }));
        for round in 0..2 {
            pool.send(Outbound::Subscribe { id: id.clone(), filter: filter(), scope: Scope::Own }).await.unwrap();
            let mut answered = false;
            for _ in 0..50 {
                answered = pool.live_answered(&id, &Scope::Own, long).await;
                if answered {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(answered, "round {round}");
        }
        assert!(!pool.live_answered(&id, &server("elsewhere"), Duration::ZERO).await, "no relay of that scope");
        pool.send(Outbound::Unsubscribe { id: id.clone() }).await.unwrap();
        assert!(!pool.live_answered(&id, &Scope::Own, Duration::ZERO).await, "let go");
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

    /// The routes of the channels are the process's: a test that puts them
    /// in place holds this while they are, so that no two tests of the
    /// channels run at once.
    static ROUTES_OF_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A channel's scope is the relays its routes name, of whichever
    /// server, and what its subscriptions and its catch-up bring goes to
    /// the routes' stream, not to the ingress's; without routes it is the
    /// home set again. The routes are the process's: the tests of the
    /// channels take turns (`ROUTES_OF_TESTS`).
    #[tokio::test]
    async fn a_channel_reaches_the_relays_of_its_routes_and_is_heard_on_their_stream() {
        let _routes = ROUTES_OF_TESTS.lock().await;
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
    /// falls back to the REQ. `refuse` answers every EVENT with `OK false`.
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
                            ("EVENT", "refuse") => vec![serde_json::json!(["OK", sub["id"], false, "blocked: not here"])],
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
                // Asked and not answered: named, for the caller to ask again.
                let named: Vec<&RelayUrl> = ack.rejected_by.iter().map(|(r, _)| r).collect();
                assert_eq!(named, if answered { vec![] } else { vec![&url] }, "{answer}: catch-up {ack:?}");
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

    /// The watch of the sockets as the tests run it: a second's tick and patience.
    const QUICK_WATCH: crate::ws::Liveness = crate::ws::Liveness { tick: Duration::from_secs(1), patience: Duration::from_secs(1) };

    /// Until `what` holds, or `WAIT`, polling.
    async fn until(what: &str, mut cond: impl AsyncFnMut() -> bool) {
        let until = std::time::Instant::now() + WAIT;
        while !cond().await {
            assert!(std::time::Instant::now() < until, "never: {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A link that stalls with its connection up (no FIN, no RST, nothing
    /// passes either way) is closed by the watch of the pool, not after the
    /// pings of nostr-sdk (55 s, twice, past `WAIT`), and connected again.
    #[tokio::test]
    async fn a_connection_that_stalls_is_closed_by_the_watch_and_made_anew() {
        let (_relay, relay_url) = local_relay().await;
        let (url, swallow, accepted) = black_hole(&relay_url).await;
        let pool = RelayPool::watched_by(None, QUICK_WATCH);
        pool.set_relays(vec![home(&url)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        let made = accepted.load(Ordering::SeqCst);
        swallow.store(true, Ordering::SeqCst);
        until("the stalled connection is closed", async || pool.sockets.watched().1 == 1).await;
        // Its next attempt waits nostr-sdk's 3 s at least: the way carries
        // again before it.
        swallow.store(false, Ordering::SeqCst);
        until("connected anew", async || {
            accepted.load(Ordering::SeqCst) > made && pool.status().await.relays[0].state == RelayState::Connected
        })
        .await;
        assert_eq!(pool.sockets.watched().1, 1, "the new connection is left alone");
        pool.shutdown().await;
    }

    /// A connection that is idle and answers the pings is left alone over
    /// many looks: a ping each, nothing closed, nothing made anew.
    #[tokio::test]
    async fn an_idle_connection_that_answers_is_left_alone() {
        let (_relay, relay_url) = local_relay().await;
        let (url, _, accepted) = black_hole(&relay_url).await;
        let pool = RelayPool::watched_by(None, QUICK_WATCH);
        pool.set_relays(vec![home(&url)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        let made = accepted.load(Ordering::SeqCst);
        until("four looks pinged the idle connection", async || pool.sockets.watched().0 >= 4).await;
        assert_eq!(pool.sockets.watched().1, 0, "nothing closed");
        assert_eq!(accepted.load(Ordering::SeqCst), made, "nothing made anew");
        assert_eq!(pool.status().await.relays[0].state, RelayState::Connected);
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

    /// nostr-sdk's local relay ends a REQ by ids it answered in full with
    /// `CLOSED <id> ""` after the EOSE; vrelay and strfry do not. Its sync
    /// reuses one id for its batches, so that late CLOSED ends a long
    /// reconciliation at its second batch. A way to the relay that drops
    /// those frames, as the stand's proxy does.
    async fn without_closed_after_eose(to: &RelayUrl) -> RelayUrl {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as WsMessage;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = to.as_str().to_string();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let target = target.clone();
                tokio::spawn(async move {
                    let Ok(client) = tokio_tungstenite::accept_async(tcp).await else { return };
                    let host = target.trim_start_matches("ws://").to_string();
                    let Ok(up) = tokio::net::TcpStream::connect(&host).await else { return };
                    let Ok((relay, _)) = tokio_tungstenite::client_async(target.as_str(), up).await else { return };
                    let (mut client_tx, mut client_rx) = client.split();
                    let (mut relay_tx, mut relay_rx) = relay.split();
                    let up = async move {
                        while let Some(Ok(frame)) = client_rx.next().await {
                            if relay_tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    };
                    let down = async move {
                        while let Some(Ok(frame)) = relay_rx.next().await {
                            if let WsMessage::Text(text) = &frame {
                                if text.starts_with("[\"CLOSED\"") && text.ends_with(",\"\"]") {
                                    continue;
                                }
                            }
                            if client_tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! { _ = up => {}, _ = down => {} }
                });
            }
        });
        RelayUrl::parse(&format!("ws://127.0.0.1:{port}")).unwrap()
    }

    /// `n` notes of `author` stored on the relay at `url`.
    async fn store_notes(url: &RelayUrl, author: &Keys, n: usize) {
        let client = Client::default();
        client.add_relay(url.as_str()).await.unwrap();
        client.connect().and_wait(WAIT).await;
        let events: Vec<Event> =
            (0..n).map(|i| EventBuilder::new(Kind::TextNote, format!("note {i}")).finalize(author).unwrap()).collect();
        let sent: Vec<bool> = futures_util::stream::iter(events.iter())
            .map(|ev| {
                let client = &client;
                async move { client.send_event(ev).await.is_ok_and(|out| !out.success.is_empty()) }
            })
            .buffer_unordered(64)
            .collect()
            .await;
        assert_eq!(sent.iter().filter(|ok| **ok).count(), n, "the relay took every note");
        client.shutdown().await;
    }

    /// A catch-up bigger than every buffer between the socket and the
    /// ingress, read by an ingress that takes its time: every event the
    /// reconciliation named reaches the stream as history, none lost on the
    /// way (audit §4.2: 6000 sent, about 3000 kept).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_catch_up_of_thousands_hands_every_event_over() {
        const N: usize = 6000;
        let relay = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder()
                .rate_limit(nostr_sdk::local_relay::RateLimit { max_reqs: 500, notes_per_minute: 100_000 })
                .messages_per_minute(100_000)
        })
        .await;
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let alice = Keys::generate();
        store_notes(&url, &alice, N).await;

        let way = without_closed_after_eose(&url).await;
        let pool = RelayPool::new(None);
        let mut inbox = pool.events();
        pool.set_relays(vec![home(&way)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        let reader = tokio::spawn(async move {
            let mut synced = HashSet::new();
            let mut read = 0usize;
            while let Some(raw) = inbox.recv().await {
                read += 1;
                // An ingress that decrypts and writes: slower than a relay.
                if read.is_multiple_of(50) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                if matches!(raw.source, EventSource::Sync { .. }) {
                    synced.insert(raw.id.as_hex().to_string());
                    if synced.len() == N {
                        return synced.len();
                    }
                }
            }
            synced.len()
        });
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let ack = pool.send(Outbound::Sync { scope: Scope::Own, filter, local: vec![] }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()], "the relay answered");
        let got = tokio::time::timeout(WAIT * 2, reader).await.expect("every event reaches the stream").unwrap();
        assert_eq!(got, N);
        assert_eq!(pool.events_dropped(), 0);
        pool.shutdown().await;
    }

    /// A relay that ends the run of a reconciliation early — nostr-sdk's
    /// local relay as it is, which answers the CLOSE of a batch with
    /// `CLOSED` and so ends the run at its second batch — still gives all
    /// it holds: what the run named and did not bring is asked by its ids.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_run_that_ends_before_all_came_is_made_whole_by_ids() {
        const N: usize = 350;
        let relay = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder()
                .rate_limit(nostr_sdk::local_relay::RateLimit { max_reqs: 500, notes_per_minute: 100_000 })
                .messages_per_minute(100_000)
        })
        .await;
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let alice = Keys::generate();
        store_notes(&url, &alice, N).await;

        let pool = RelayPool::new(None);
        let mut inbox = pool.events();
        pool.set_relays(vec![home(&url)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        let reader = tokio::spawn(async move {
            let mut synced = HashSet::new();
            while let Some(raw) = inbox.recv().await {
                if matches!(raw.source, EventSource::Sync { .. }) {
                    synced.insert(raw.id.as_hex().to_string());
                    if synced.len() == N {
                        break;
                    }
                }
            }
            synced.len()
        });
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let ack = pool.send(Outbound::Sync { scope: Scope::Own, filter, local: vec![] }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![url.clone()], "the relay answered");
        let got = tokio::time::timeout(WAIT * 2, reader).await.expect("every event reaches the stream").unwrap();
        assert_eq!(got, N);
        pool.shutdown().await;
    }

    /// A relay that refuses the first REQ of `dm-live` with `error:`, as
    /// vrelay does when its store fails a read, and takes the next.
    #[derive(Debug, Default)]
    struct Hiccup {
        refused: AtomicBool,
    }

    impl nostr_sdk::local_relay::QueryPolicy for Hiccup {
        fn admit_query<'a>(
            &'a self,
            _: &'a mut Filter,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
            use nostr_sdk::local_relay::QueryPolicyResult;
            let first = !self.refused.swap(true, Ordering::SeqCst);
            Box::pin(async move {
                if first {
                    QueryPolicyResult::reject(MachineReadablePrefix::Error, "the stored events could not be read, ask again")
                } else {
                    QueryPolicyResult::Accept
                }
            })
        }
    }

    /// A live subscription a relay closed with `error:` is asked again, and
    /// what is published after reaches the stream (audit §4.3: nostr-sdk
    /// dropped it for good).
    #[tokio::test]
    async fn a_live_subscription_closed_with_an_error_is_asked_again() {
        let relay = messenger_testkit::local_relay_with(|| LocalRelay::builder().query_policy(Hiccup::default())).await;
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let alice = Keys::generate();
        let sender = connected_pool(Some(alice.clone()), vec![home(&url)]).await;
        let receiver = RelayPool::new(None);
        let mut inbox = receiver.events();
        receiver.set_relays(vec![home(&url)]).await.unwrap();
        assert!(wait_connected(&receiver, WAIT.as_secs()).await);
        let filter = CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        receiver.send(Outbound::Subscribe { id: SubId("dm-live".into()), filter, scope: Scope::Own }).await.unwrap();
        // Past the first wait of the backoff: the REQ went again.
        tokio::time::sleep(CLOSED_BACKOFF[0] + Duration::from_secs(1)).await;

        let note = signed_note(&alice, "after the hiccup");
        assert!(sender.send(Outbound::PublishOwn { event: note.clone() }).await.unwrap().is_delivered());
        let got = tokio::time::timeout(WAIT, async {
            loop {
                let raw = inbox.recv().await.expect("the stream");
                if raw.id == note.id {
                    return raw;
                }
            }
        })
        .await
        .expect("the subscription is live again");
        assert!(matches!(got.source, EventSource::Relay { .. }));
        sender.shutdown().await;
        receiver.shutdown().await;
    }

    /// Which EOSE answers a live request as it stands: a request sent
    /// again goes under the id of the one before, so the first EOSE after
    /// it counts only when none of the old one can be on its way.
    #[test]
    fn an_answer_counts_for_the_request_as_it_stands() {
        let live = Live::default();
        let f = || Filter::new().kind(Kind::from(10390));
        let (a, b, c) = ("wss://a/".to_string(), "wss://b/".to_string(), "wss://c/".to_string());
        let both = [a.clone(), b.clone()];
        let long = Duration::from_secs(3600);
        assert!(!live.answered_by("s", &both, Duration::ZERO), "not held");

        // The first request of the id: its first EOSE is its own.
        live.put("s", f(), &both);
        assert!(!live.answered_by("s", &both, Duration::ZERO), "nobody answered");
        live.answered(&a, "s");
        assert!(!live.answered_by("s", &both, long), "one of two, and the other may still answer");
        assert!(live.answered_by("s", &both, Duration::ZERO), "one of two, the patience over");
        assert!(live.answered_by("s", std::slice::from_ref(&a), long), "every connected one");
        assert!(!live.answered_by("s", &[], Duration::ZERO), "no relay connected");
        live.answered(&b, "s");
        assert!(live.answered_by("s", &both, long));
        live.answered("wss://a/", "another");
        assert!(!live.answered_by("another", &both, Duration::ZERO), "an EOSE of a request not held is nothing");

        // Sent again once both had answered: no old EOSE is on its way.
        live.put("s", f(), &both);
        assert!(!live.answered_by("s", &both, Duration::ZERO), "the new request is not answered by the old answers");
        live.answered(&a, "s");
        live.answered(&b, "s");
        assert!(live.answered_by("s", &both, long));

        // Sent again, and again before anybody answered: the first EOSE
        // may be of the request before; the second cannot be.
        live.put("s", f(), &both);
        live.put("s", f(), &both);
        live.answered(&a, "s");
        live.answered(&b, "s");
        assert!(!live.answered_by("s", &both, Duration::ZERO), "maybe the answers of the request before");
        live.answered(&a, "s");
        assert!(live.answered_by("s", &both, Duration::ZERO));
        assert!(!live.answered_by("s", &both, long));
        live.answered(&b, "s");
        assert!(live.answered_by("s", &both, long));

        // A relay that was not connected when the request was made got it
        // alone, when it connected: its first EOSE is this request's.
        live.put("s", f(), &both);
        live.answered(&c, "s");
        assert!(live.answered_by("s", std::slice::from_ref(&c), long));
        // And the one after: it had answered for sure.
        live.put("s", f(), std::slice::from_ref(&c));
        live.answered(&c, "s");
        assert!(live.answered_by("s", std::slice::from_ref(&c), long));

        // Let go and asked anew: an EOSE of the request let go may be on
        // its way to a connected relay.
        live.remove("s");
        assert!(!live.answered_by("s", std::slice::from_ref(&c), Duration::ZERO));
        live.put("s", f(), std::slice::from_ref(&c));
        live.answered(&c, "s");
        assert!(!live.answered_by("s", std::slice::from_ref(&c), Duration::ZERO));
        live.answered(&c, "s");
        assert!(live.answered_by("s", std::slice::from_ref(&c), long));
    }

    #[test]
    fn a_closed_subscription_waits_by_the_reason() {
        assert_eq!(on_closed("error: ask again", 0), OnClosed::Reask(Duration::from_secs(2)));
        assert_eq!(on_closed("error: ask again", 1), OnClosed::Reask(Duration::from_secs(5)));
        assert_eq!(on_closed("error: ask again", 2), OnClosed::Reask(Duration::from_secs(15)));
        assert_eq!(on_closed("error: ask again", 9), OnClosed::Reask(Duration::from_secs(60)));
        assert_eq!(on_closed("too many subscriptions", 0), OnClosed::Reask(Duration::from_secs(2)), "no prefix");
        assert_eq!(on_closed("rate-limited: slow down", 0), OnClosed::Reask(RATE_LIMITED_WAIT));
        assert_eq!(on_closed("rate-limited: slow down", 9), OnClosed::Reask(Duration::from_secs(60)));
        assert_eq!(on_closed("auth-required: sign in", 0), OnClosed::Leave);
        assert_eq!(on_closed("restricted: not a member", 0), OnClosed::Leave);
        assert_eq!(on_closed("blocked: spam", 0), OnClosed::GiveUp);
        assert_eq!(on_closed("invalid: bad filter", 0), OnClosed::GiveUp);
    }

    /// A relay of the pool that connects again calls for a catch-up; the
    /// first connection of all does not, the session's own catch-up is there.
    #[tokio::test]
    async fn a_relay_that_connects_again_calls_for_a_catch_up() {
        let (_relay, relay_url) = local_relay().await;
        let (url, _, accepted) = black_hole(&relay_url).await;
        let pool = RelayPool::new(None);
        let mut wanted = pool.resync_wanted();
        pool.set_relays(vec![home(&url)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        assert!(!wanted.has_changed().unwrap(), "the first connection");
        let before = accepted.load(Ordering::SeqCst);
        pool.reopen();
        tokio::time::timeout(WAIT, wanted.changed()).await.expect("a catch-up is called for").unwrap();
        assert!(accepted.load(Ordering::SeqCst) > before);
        pool.shutdown().await;
    }

    /// The first connection of a relay that comes up after another calls
    /// for a catch-up: the one of the start may have gone without it, and
    /// its live subscriptions bring nothing it holds.
    #[tokio::test]
    async fn a_relay_that_comes_up_after_the_first_calls_for_a_catch_up() {
        let (_a, a_url) = local_relay().await;
        let (_b, b_url) = local_relay().await;
        let pool = RelayPool::new(None);
        let mut wanted = pool.resync_wanted();
        pool.set_relays(vec![home(&a_url)]).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        assert!(!wanted.has_changed().unwrap(), "the first connection of all");
        pool.set_relays(vec![home(&a_url), home(&b_url)]).await.unwrap();
        tokio::time::timeout(WAIT, wanted.changed()).await.expect("a catch-up is called for").unwrap();
        pool.shutdown().await;
    }

    fn raw_note(i: usize) -> RawEvent {
        RawEvent {
            id: EventId::parse(&format!("{i:064x}")).unwrap(),
            kind: 1,
            pubkey: PubKey::parse(&"a".repeat(64)).unwrap(),
            created_at: Timestamp(0),
            json: serde_json::json!({}),
            source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
        }
    }

    /// The lane keeps the order, holds what the ingress has not taken up to
    /// its bound, counts what it drops past it, and ends once closed and
    /// empty.
    #[tokio::test]
    async fn the_lane_holds_up_to_its_bound() {
        let lane = Lane::default();
        for i in 0..LANE_MAX_EVENTS {
            assert!(lane.push(raw_note(i), 1));
        }
        assert!(!lane.push(raw_note(LANE_MAX_EVENTS), 1), "past the bound");
        assert_eq!(lane.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(lane.pop().await.unwrap().id, raw_note(0).id);
        assert!(lane.push(raw_note(LANE_MAX_EVENTS + 1), 1), "room again");
        assert!(!lane.push(raw_note(0), LANE_MAX_BYTES), "past the bytes");
        lane.close();
        let mut left = 0;
        while lane.pop().await.is_some() {
            left += 1;
        }
        assert_eq!(left, LANE_MAX_EVENTS);
    }

    /// How `neg_way` treats a NEG-OPEN of the client.
    const NEG_PASS: u8 = 0;
    /// Swallowed: the relay never hears of the run, the client waits.
    const NEG_MUTE: u8 = 1;
    /// Answered by a NOTICE nostr-sdk reads as «no NIP-77 here», as an
    /// old relay says it.
    const NEG_UNKNOWN: u8 = 2;

    /// A way to the relay at `to` that writes down every frame the client
    /// sends, and treats its NEG-OPEN as `mode` says (`NEG_PASS`,
    /// `NEG_MUTE`, `NEG_UNKNOWN`) while everything else passes.
    async fn neg_way(to: &RelayUrl) -> (RelayUrl, Arc<std::sync::atomic::AtomicU8>, Arc<Mutex<Vec<serde_json::Value>>>) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message as WsMessage;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = to.as_str().to_string();
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(NEG_PASS));
        let sent: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let (mode_of, sent_of) = (mode.clone(), sent.clone());
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (target, mode, sent) = (target.clone(), mode_of.clone(), sent_of.clone());
                tokio::spawn(async move {
                    let Ok(client) = tokio_tungstenite::accept_async(tcp).await else { return };
                    let host = target.trim_start_matches("ws://").to_string();
                    let Ok(up) = tokio::net::TcpStream::connect(&host).await else { return };
                    let Ok((relay, _)) = tokio_tungstenite::client_async(target.as_str(), up).await else { return };
                    let (mut client_tx, mut client_rx) = client.split();
                    let (mut relay_tx, mut relay_rx) = relay.split();
                    let (to_client, mut for_client) = mpsc::unbounded_channel::<WsMessage>();
                    let said = to_client.clone();
                    let up = async move {
                        while let Some(Ok(frame)) = client_rx.next().await {
                            if let WsMessage::Text(text) = &frame {
                                let msg: serde_json::Value = serde_json::from_str(text.as_str()).unwrap_or_default();
                                sent.lock().unwrap().push(msg.clone());
                                if msg[0] == "NEG-OPEN" {
                                    match mode.load(Ordering::SeqCst) {
                                        NEG_MUTE => continue,
                                        NEG_UNKNOWN => {
                                            let notice = serde_json::json!(["NOTICE", "ERROR: bad msg: unknown cmd"]).to_string();
                                            let _ = said.send(WsMessage::Text(notice.into()));
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            if relay_tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    };
                    let down = async move {
                        while let Some(Ok(frame)) = relay_rx.next().await {
                            if to_client.send(frame).is_err() {
                                break;
                            }
                        }
                    };
                    let write = async move {
                        while let Some(frame) = for_client.recv().await {
                            if client_tx.send(frame).await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::select! { _ = up => {}, _ = down => {}, _ = write => {} }
                });
            }
        });
        (RelayUrl::parse(&format!("ws://127.0.0.1:{port}")).unwrap(), mode, sent)
    }

    /// The frames the client sent since the last look, taken.
    fn frames(sent: &Mutex<Vec<serde_json::Value>>) -> Vec<serde_json::Value> {
        std::mem::take(&mut *sent.lock().unwrap())
    }

    /// Whether `frames` hold a plain REQ: one not of ids, which a
    /// reconciliation sends for what it named.
    fn plain_req(frames: &[serde_json::Value]) -> bool {
        frames.iter().any(|f| f[0] == "REQ" && f.as_array().is_some_and(|a| a[2..].iter().all(|filter| filter.get("ids").is_none())))
    }

    /// A relay known to speak Negentropy whose run was cut gets no plain
    /// REQ in its stead (on a slow link that REQ is the whole window again)
    /// and counts as not answered; one not known so still does, after its
    /// probe; one that says it does not speak it is known so no longer and
    /// is asked by the REQ. Each run fails for real, on the wire: its
    /// NEG-OPEN never reaches the relay, or is answered by a NOTICE.
    #[tokio::test]
    async fn a_relay_known_to_speak_negentropy_is_not_asked_by_a_req_when_its_run_fails() {
        let (_relay, relay_url) = local_relay().await;
        let alice = Keys::generate();
        let writer = connected_pool(Some(alice.clone()), vec![home(&relay_url)]).await;
        assert!(writer.send(Outbound::PublishOwn { event: signed_note(&alice, "stored") }).await.unwrap().is_delivered());
        writer.shutdown().await;
        let (way, mode, sent) = neg_way(&relay_url).await;
        let pool = connected_pool(None, vec![home(&way)]).await;
        let filter = || CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let catch_up = || pool.send(Outbound::Sync { scope: Scope::Own, filter: filter(), local: vec![] });
        assert!(!negentropy_spoken(way.as_str()), "a relay of this test alone");

        // Not known: the probe runs out, and the REQ answers.
        mode.store(NEG_MUTE, Ordering::SeqCst);
        let ack = catch_up().await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()], "answered by the REQ");
        let sent_now = frames(&sent);
        assert!(sent_now.iter().any(|f| f[0] == "NEG-OPEN") && plain_req(&sent_now), "{sent_now:?}");
        assert!(!negentropy_spoken(way.as_str()), "nothing told that it speaks it");

        // A run that goes through: known from now on.
        mode.store(NEG_PASS, Ordering::SeqCst);
        let ack = catch_up().await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()]);
        assert!(!plain_req(&frames(&sent)), "reconciled");
        assert!(negentropy_spoken(way.as_str()));

        // Known, and the run cut: no REQ, no answer; still known.
        mode.store(NEG_MUTE, Ordering::SeqCst);
        let ack = catch_up().await.unwrap();
        assert!(ack.accepted_by.is_empty(), "a cut run is no catch-up: {ack:?}");
        assert_eq!(ack.rejected_by.iter().map(|(r, _)| r).collect::<Vec<_>>(), vec![&way], "asked and not answered: {ack:?}");
        let sent_now = frames(&sent);
        assert!(sent_now.iter().any(|f| f[0] == "NEG-OPEN"), "{sent_now:?}");
        assert!(!plain_req(&sent_now), "no plain REQ to a relay known to speak it: {sent_now:?}");
        assert!(negentropy_spoken(way.as_str()));

        // Known, and it says it does not speak it: the REQ, and known no
        // longer.
        mode.store(NEG_UNKNOWN, Ordering::SeqCst);
        let ack = catch_up().await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()], "answered by the REQ");
        assert!(plain_req(&frames(&sent)));
        assert!(!negentropy_spoken(way.as_str()));
        pool.shutdown().await;
    }

    /// The kinds of nostr-sdk's errors of a run: what says the relay does
    /// not speak NIP-77, what refuses the run, what is the link's.
    #[test]
    fn a_failed_run_is_read_by_the_kind_of_its_error() {
        use nostr_sdk::error::ErrorKind as K;
        assert_eq!(failed_run(K::Unsupported), Synced::Unspoken);
        assert_eq!(failed_run(K::Protocol), Synced::Unspoken);
        assert_eq!(failed_run(K::Rejected), Synced::Refused);
        for kind in [K::Timeout, K::State, K::Other, K::Transport, K::IO] {
            assert_eq!(failed_run(kind), Synced::Cut, "{kind:?}");
        }
    }

    /// A routed channel's scope with a set of its own is reconciled against
    /// it: only the event missing from the set is asked of the relay (by
    /// its id, no plain REQ), comes over the wire and reaches the channels'
    /// stream; without a set it is fetched by the REQ, as before.
    #[tokio::test]
    async fn a_routed_channel_with_a_set_of_its_own_is_reconciled() {
        let _routes = ROUTES_OF_TESTS.lock().await;
        let (_relay, relay_url) = local_relay().await;
        let alice = Keys::generate();
        let writer = connected_pool(Some(alice.clone()), vec![home(&relay_url)]).await;
        let notes: Vec<WireEvent> = (0..3).map(|i| signed_note(&alice, &format!("post {i}"))).collect();
        for note in &notes {
            assert!(writer.send(Outbound::PublishOwn { event: note.clone() }).await.unwrap().is_delivered());
        }
        writer.shutdown().await;
        let (way, _, sent) = neg_way(&relay_url).await;
        let cid = "e".repeat(64);
        let (tx, mut channels) = mpsc::unbounded_channel();
        let (of_cid, url) = (cid.clone(), way.clone());
        route_channels(Some(ChannelRoutes { relays: Arc::new(move |id: &str| if id == of_cid { vec![url.clone()] } else { Vec::new() }), events: tx }));
        let pool = connected_pool(None, vec![of_server(&way, "b")]).await;
        let mut ingress = pool.events();
        let channel = Scope::Channel { id: cid };
        let filter = || CoreFilter(serde_json::json!({ "kinds": [1], "authors": [alice.public_key().to_hex()] }));
        let held: Vec<messenger_core::SyncItem> = notes[..2]
            .iter()
            .map(|n| messenger_core::SyncItem { id: n.id.clone(), created_at: Timestamp(n.json["created_at"].as_i64().unwrap()) })
            .collect();
        frames(&sent);
        let ack = pool.send(Outbound::Sync { scope: channel.clone(), filter: filter(), local: held }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()]);
        let sent_now = frames(&sent);
        assert!(sent_now.iter().any(|f| f[0] == "NEG-OPEN") && !plain_req(&sent_now), "reconciled: {sent_now:?}");
        let asked: Vec<&serde_json::Value> = sent_now.iter().filter(|f| f[0] == "REQ").collect();
        assert!(asked.iter().all(|f| f[2]["ids"] == serde_json::json!([notes[2].id.as_hex()])), "only the missing one asked: {asked:?}");
        // Handed over before the call returned: read now, without a wait.
        let mut got = Vec::new();
        while let Ok(raw) = channels.try_recv() {
            got.push((raw.id.as_hex().to_string(), raw.source));
        }
        assert_eq!(got, vec![(notes[2].id.as_hex().to_string(), EventSource::Sync { url: way.clone() })]);
        // What came over the wire, the ingress's stream shows too: every
        // event a relay sends passes `Admit`, a catch-up's as well (its
        // subscription is not one of `channel:…`). Only the missing one.
        let mut wire = Vec::new();
        while let Ok(raw) = ingress.try_recv() {
            wire.push(raw.id.as_hex().to_string());
        }
        assert_eq!(wire, vec![notes[2].id.as_hex().to_string()], "only the missing one came over the wire");

        // No set of its own: the REQ, and every event.
        let ack = pool.send(Outbound::Sync { scope: channel, filter: filter(), local: vec![] }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![way.clone()]);
        assert!(plain_req(&frames(&sent)), "fetched");
        let mut all = 0;
        while channels.try_recv().is_ok() {
            all += 1;
        }
        assert_eq!(all, 3);
        route_channels(None);
        pool.shutdown().await;
    }

    /// A pool on `relays`, connected to all of them, that waits `ok` for
    /// each relay's `OK` and `grace` after the first acceptance.
    async fn patient_pool(keys: Option<Keys>, relays: Vec<RelayConfig>, ok: Duration, grace: Duration) -> RelayPool {
        let mut pool = RelayPool::new(keys);
        pool.patience = Patience { ok, auth: ok, grace };
        pool.set_relays(relays).await.unwrap();
        assert!(wait_connected(&pool, WAIT.as_secs()).await);
        pool
    }

    /// A publish returns once a relay took the event and the grace passed,
    /// not when the slowest relay has spoken: one relay healthy and one
    /// stalled (its connection up, nothing passing), the publish is back
    /// long before the stalled one's time, the healthy one alone took it
    /// and holds it, and the stalled one is in neither list. Both healthy,
    /// both took it. Both stalled, nothing is taken: the publish waits for
    /// each one's time and names both.
    #[tokio::test]
    async fn a_publish_does_not_wait_for_the_slowest_relay() {
        let (_a, healthy) = local_relay().await;
        let (_b, behind) = local_relay().await;
        let (stalled, swallow, _) = black_hole(&behind).await;
        let alice = Keys::generate();
        // The stalled relay's time: past what the test waits for the
        // publish, which comes back after the grace.
        let pool = patient_pool(Some(alice.clone()), vec![home(&healthy), home(&stalled)], WAIT * 2, Duration::from_millis(300)).await;

        // Both healthy: both are in the ack.
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "both") }).await.unwrap();
        let mut took: Vec<&str> = ack.accepted_by.iter().map(RelayUrl::as_str).collect();
        took.sort();
        let mut both = vec![healthy.as_str(), stalled.as_str()];
        both.sort();
        assert_eq!((took, ack.rejected_by.len()), (both, 0), "{ack:?}");

        swallow.store(true, Ordering::SeqCst);
        let ack = tokio::time::timeout(WAIT, pool.send(Outbound::PublishOwn { event: signed_note(&alice, "one") }))
            .await
            .expect("back after the grace, not after the stalled relay's time")
            .unwrap();
        assert_eq!(ack.accepted_by, vec![healthy.clone()], "{ack:?}");
        assert!(ack.rejected_by.is_empty(), "a relay that has not answered is no refusal: {ack:?}");
        assert!(notes_on(&healthy, &alice).await.contains(&"one".to_string()));
        pool.shutdown().await;

        // Both stalled: nothing taken, after each one's time, both named.
        let (first, swallow_first, _) = black_hole(&healthy).await;
        let (second, swallow_second, _) = black_hole(&behind).await;
        let ok = Duration::from_secs(1);
        let pool = patient_pool(Some(alice.clone()), vec![home(&first), home(&second)], ok, Duration::from_millis(300)).await;
        swallow_first.store(true, Ordering::SeqCst);
        swallow_second.store(true, Ordering::SeqCst);
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "none") }).await.unwrap();
        assert!(!ack.is_delivered(), "{ack:?}");
        assert_eq!(ack.rejected_by.len(), 2, "both ran out of time: {ack:?}");
        pool.shutdown().await;
    }

    /// A relay that refuses the event before the publish returns is in
    /// `rejected_by`, the one that took it in `accepted_by`; one that
    /// refuses alone is no delivery.
    #[tokio::test]
    async fn a_refusal_that_came_in_time_is_in_the_ack() {
        let (_a, healthy) = local_relay().await;
        let refusing = scripted_relay("refuse").await;
        let alice = Keys::generate();
        let pool = patient_pool(Some(alice.clone()), vec![home(&healthy), home(&refusing)], WAIT, Duration::from_millis(300)).await;
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "one") }).await.unwrap();
        assert_eq!(ack.accepted_by, vec![healthy.clone()], "{ack:?}");
        assert_eq!(ack.rejected_by.len(), 1, "{ack:?}");
        assert_eq!(ack.rejected_by[0].0, refusing);
        assert!(ack.rejected_by[0].1.contains("blocked: not here"), "{ack:?}");
        pool.shutdown().await;

        let pool = patient_pool(Some(alice.clone()), vec![home(&refusing)], WAIT, Duration::from_millis(300)).await;
        let ack = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "two") }).await.unwrap();
        assert!(!ack.is_delivered(), "{ack:?}");
        assert_eq!(ack.rejected_by.len(), 1, "{ack:?}");
        pool.shutdown().await;
    }

    /// While a publish waits for a stalled relay, the list of the pool is
    /// not locked: with a change of the set queued behind it (`set_relays`
    /// takes the list for writing), the status and a subscribe still
    /// answer. nostr-sdk's own `send_event` held the list for its whole
    /// wait, and the queued writer held every reader after it.
    #[tokio::test]
    async fn a_publish_that_waits_locks_nothing() {
        use futures_util::FutureExt;
        let (_b, behind) = local_relay().await;
        let (stalled, swallow, _) = black_hole(&behind).await;
        let alice = Keys::generate();
        let pool = patient_pool(Some(alice.clone()), vec![home(&stalled)], WAIT * 2, WAIT).await;
        swallow.store(true, Ordering::SeqCst);

        let publish = pool.send(Outbound::PublishOwn { event: signed_note(&alice, "waits") });
        tokio::pin!(publish);
        assert!(publish.as_mut().now_or_never().is_none(), "the publish waits for the stalled relay");
        // A writer of the list, queued (or done) behind the publish.
        let change = pool.set_relays(vec![home(&stalled)]);
        tokio::pin!(change);
        let _ = change.as_mut().now_or_never();

        let status = tokio::time::timeout(WAIT, pool.status()).await.expect("the status answers while the publish waits");
        assert_eq!(status.relays.len(), 1);
        let filter = CoreFilter(serde_json::json!({ "kinds": [1] }));
        tokio::time::timeout(WAIT, pool.send(Outbound::Subscribe { id: SubId("x".into()), filter, scope: Scope::Own }))
            .await
            .expect("a subscribe answers while the publish waits")
            .unwrap();
        assert!(publish.as_mut().now_or_never().is_none(), "and the publish still waits");
        pool.shutdown().await;
    }

    /// A foreign inbox relay of the peer takes the message over a
    /// connection of its own, and leaves the pool when its send ended.
    #[tokio::test]
    async fn a_foreign_inbox_relay_takes_it_and_leaves() {
        let (_a, own) = local_relay().await;
        let (_f, foreign) = local_relay().await;
        let alice = Keys::generate();
        let pool = patient_pool(Some(alice.clone()), vec![home(&own)], WAIT, Duration::from_millis(300)).await;
        let note = signed_note(&alice, "to the peer");
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let ack = pool
            .send(Outbound::PublishToInbox { recipient: peer, event: note, hint_relays: vec![foreign.clone()] })
            .await
            .unwrap();
        assert_eq!(ack.accepted_by, vec![foreign.clone()], "{ack:?}");
        assert!(notes_on(&foreign, &alice).await.contains(&"to the peer".to_string()));
        let left: Vec<String> = pool.status().await.relays.iter().map(|r| r.url.as_str().to_string()).collect();
        assert_eq!(left, vec![own.as_str().to_string()], "the foreign relay left the pool");
        pool.shutdown().await;
    }
}
