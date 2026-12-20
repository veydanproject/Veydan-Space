// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The websocket of a relay, through a bridge when the rule says so.
//!
//! `nostr-sdk` opens its websockets itself and offers one seam: a
//! transport that is handed the address and gives back the two halves of a
//! connection. This transport asks `messenger-vlink` which way the relay is
//! reached:
//!
//! - directly: the stream comes from this machine (happy eyeballs, as the
//!   transport of `nostr-sdk` connects), and the rest is as through a
//!   bridge — TLS of the messenger's own configuration, not the default
//!   provider of the process, which a program embedding the messenger (a
//!   bot on the SDK) may have installed without the hybrid post-quantum
//!   key exchange; the limits of the library's reading stay as they were;
//! - through a bridge: the stream comes from the bridge, TLS to the relay
//!   is spoken over it with the same roots as every HTTPS request of the
//!   messenger, and the websocket is opened on top.
//!
//! A SOCKS proxy `nostr-sdk` would hand the transport (none: the pool
//! sets none, the way through a bridge is the messenger's own) is left to
//! the transport of `nostr-sdk`.
//!
//! Every connection, either way, is kept on a list ([`Sockets`]): after the
//! device slept, or on a link that stalls with the connection still up, a
//! socket may look open and carry nothing, and only a ping tells. One that
//! stays silent is closed, and `nostr-sdk` connects anew: at a wake
//! ([`Sockets::probe`]), and at any time by the watch of the pool
//! ([`Sockets::watch`]), well before the pings of `nostr-sdk` (55 s, twice).
//!
//! The address is not logged anywhere here with its query: it may carry the
//! relay's key. Its base (`base_of`) is, as the pool logs it.

use std::fmt;
use std::future::{poll_fn, Future};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{ready, Context, Poll};
use std::time::Duration;

use async_wsocket::message::CloseFrame;
use async_wsocket::Message;
use futures_util::stream::SplitSink;
use futures_util::{Sink, SinkExt, StreamExt};
use messenger_vlink::{Net, Route};
use nostr_sdk::error::Error;
use nostr_sdk::transport::websocket::{DefaultWebsocketTransport, WebSocketSink, WebSocketStream, WebSocketTransport};
use nostr::types::Url;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// What a relay of the project is told of the client.
const USER_AGENT: &str = "veydan-messenger";

/// What any other relay is told: what the transport of `nostr-sdk` tells
/// (its own `USER_AGENT`, which it does not export; the version is the one
/// the lock holds, checked by a test), so that a stranger's relay learns
/// no more of a client of Veydan than it did.
const FOREIGN_USER_AGENT: &str = "nostr-sdk/0.45.7";

/// Whether `host` is one of the project's: of its domain, or named by the
/// rule of the bridges (the hosts of the manifest).
fn project_host(net: &Net, host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host == "veydan.net" || host.ends_with(".veydan.net") || net.names(&host)
}

/// The largest message of a relay that is read, other than negentropy:
/// twice the largest event the relays of the project store (`maxEventSize`
/// of strfry, 128 KiB), room for the wrapping. A larger one is dropped, the
/// connection stays: an event a relay of somebody's own keeps over the
/// limit would come back on every `REQ`, and a closed connection would only
/// bring it again.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;

/// The largest negentropy message (`NEG-MSG`, `NEG-ERR`): a device with an
/// empty or old set gets one list of every id of a range (64 hex each),
/// and strfry cuts such a frame at about 500 000 bytes of its own, 1 MB in
/// hex.
pub const MAX_NEGENTROPY_BYTES: usize = 2 * 1024 * 1024;

/// What a socket opened here (through a bridge) reads at most, a frame or a
/// message: past it the connection ends. Above [`MAX_NEGENTROPY_BYTES`], so
/// that what the limits drop is dropped here as on the direct way, and the
/// connection ends only on what is no message of a relay at all. A bridge
/// carries the relays of the project alone, whose events are 128 KiB at most.
pub const MAX_BRIDGED_READ_BYTES: usize = 4 * 1024 * 1024;
const _: () = assert!(MAX_BRIDGED_READ_BYTES > MAX_NEGENTROPY_BYTES, "what the limits drop is read first");

/// Connects relays the way the rule `net` says.
#[derive(Clone)]
pub struct BridgedTransport {
    net: Net,
    sockets: Arc<Sockets>,
}

impl BridgedTransport {
    pub fn new(net: Net) -> Self {
        Self { net, sockets: Arc::default() }
    }

    /// The connections this transport opened and that are still open.
    pub fn sockets(&self) -> Arc<Sockets> {
        self.sockets.clone()
    }
}

/// Follows the rule of the process.
impl Default for BridgedTransport {
    fn default() -> Self {
        Self::new(Net::global().clone())
    }
}

impl fmt::Debug for BridgedTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BridgedTransport").field("active", &self.net.is_active()).finish()
    }
}

type Connected = Result<(WebSocketSink, WebSocketStream), Error>;

impl WebSocketTransport for BridgedTransport {
    fn support_ping(&self) -> bool {
        true
    }

    fn connect<'a>(
        &'a self,
        url: &'a Url,
        proxy: Option<SocketAddr>,
    ) -> Pin<Box<dyn Future<Output = Connected> + Send + 'a>> {
        Box::pin(async move {
            let relay = base_of(url.as_str());
            self.sockets.wait_turn(&relay).await;
            let made = async {
                match url.host_str() {
                    Some(host) if self.net.route(host) == Route::Bridge => self.through_bridge(url, host).await,
                    Some(host) if proxy.is_none() => self.directly(url, host).await,
                    _ => DefaultWebsocketTransport.connect(url, proxy).await,
                }
            };
            let halves = tokio::time::timeout(CONNECT_PATIENCE, made)
                .await
                .map_err(|_| Error::transport("the relay was not reached in time"))??;
            let ending = self.sockets.opened(&relay);
            Ok(self.sockets.keep(relay, ending, halves))
        })
    }
}

/// The payload of the pings sent from here: their pongs are not handed to
/// `nostr-sdk`, which takes a pong it did not ask for as an error.
const PROBE: &[u8] = b"veydan-alive?";

/// What is told of a connection made to a relay that had one before.
pub type Reconnected = Arc<dyn Fn(&str) + Send + Sync>;

/// Whether the attempts to connect a relay are spaced out (`Sockets::governs`).
pub type Governs = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// How long the connection itself may take, once its turn came: what
/// nostr-sdk waited before the turns were kept here.
pub const CONNECT_PATIENCE: Duration = Duration::from_secs(15);

/// The interval nostr-sdk keeps between two attempts of a relay (the
/// pool's `retry_interval`), fixed: it would stretch it from the failures
/// counted over the whole life of the pool, and a night of a sleeping
/// phone held every reconnect back a minute for good.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(3);

/// The intervals between the attempts of one outage of a relay, nostr-sdk's
/// own included, each with a jitter of a fifth (at least a second): a relay
/// deployed anew, or one that closes with 1013, is not met by every client
/// in step every three seconds, each with all its REQs and its sign-in
/// (audit §4.5). They are climbed after an attempt that did not connect,
/// after a connection the relay closed with a close frame (any code: the
/// relay's will) and after one that lived under [`LIVED_SOME`] (a link that
/// cannot hold a connection at all). After a connection that lived
/// `LIVED_SOME` and ended with no close frame from the relay (the link
/// dropped a connection that worked), the next attempt waits no longer than
/// the step [`LINK_DROP_STEP`]: a network that drops every half a minute is
/// not left offline a minute after each drop.
const OUTAGE_STEPS: [Duration; 5] = [
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(12),
    Duration::from_secs(30),
    Duration::from_secs(60),
];

/// The most a turn is held past nostr-sdk's interval: what its timeout of
/// a connection must cover, with `CONNECT_PATIENCE`.
pub const MAX_HOLD: Duration = Duration::from_secs(60 + 12);

/// A connection that lived this long ended an outage, however it ended:
/// the next attempt starts again from the first step.
const LIVED_LONG: Duration = Duration::from_secs(60);

/// A connection that lived this long and ended with no close frame from
/// the relay (an error, the end of the stream, the watch closing it as
/// silent: [`Sockets::watch`]) worked, and the link dropped it: the next
/// attempt waits no longer than the step [`LINK_DROP_STEP`]. One that lived
/// less climbs the steps: a link that connects and fails at once.
const LIVED_SOME: Duration = Duration::from_secs(15);

/// The step of an outage (counted from 1, of [`OUTAGE_STEPS`]) the attempt
/// after a connection the link dropped waits at most: 12 s.
const LINK_DROP_STEP: u32 = 3;

/// The attempts of every relay are let go at once (a change of the
/// network, a wake) at most once in this long: a link that flaps every few
/// seconds closes the connections each time, and their next attempts keep
/// their place in the steps of the outage instead of all going again, each
/// with its REQs, its sign-in and a catch-up (the owner, 2026-12-19: on a
/// bad link the app «жёстко тупит»).
pub const QUICK_GAP: Duration = Duration::from_secs(30);

/// How the watch of the sockets' life looks ([`Sockets::watch`]).
#[derive(Clone, Copy, Debug)]
pub struct Liveness {
    /// A socket that heard nothing this long is sent a ping; and the watch
    /// looks at least this often.
    pub tick: Duration,
    /// How long it then has to give a sign of life before it is closed.
    pub patience: Duration,
}

/// What a pool watches by: a socket that stalled is closed within about
/// half a minute, an idle one costs a ping each 20 s.
pub const LIVENESS: Liveness = Liveness { tick: Duration::from_secs(20), patience: Duration::from_secs(10) };

/// Milliseconds since the first call in this process: when a socket last
/// gave a sign of life, kept in an atomic.
fn now_ms() -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// The attempts of one relay in its current outage.
struct Outage {
    /// The step of the next attempt but one: attempts since the last
    /// connection that lived long, or since the connections were made anew
    /// on purpose, held at `LINK_DROP_STEP - 1` by a connection the link
    /// dropped.
    tries: u32,
    /// The last connection made, while no attempt followed it.
    last: Option<Last>,
    /// The `quick` generation it last saw.
    quick: u64,
}

/// A connection made, as its outage weighs it.
struct Last {
    at: std::time::Instant,
    ending: Arc<Ending>,
}

impl Last {
    /// How long it lived: to its end, or to now while it has not ended.
    fn lived(&self) -> Duration {
        let end = self.ending.at.get().copied().unwrap_or_else(std::time::Instant::now);
        end.saturating_duration_since(self.at)
    }
}

/// How a connection ended, as its socket saw it.
#[derive(Default)]
struct Ending {
    /// The first of: the relay's close frame read, an error or the end of
    /// its stream, the watch or a wake closing it, the socket let go.
    at: std::sync::OnceLock<std::time::Instant>,
    /// A close frame came from the relay before any went from here: the
    /// relay ended it (any code), not the link.
    by_relay: AtomicBool,
    /// A close frame went from here (nostr-sdk closing it): one read after
    /// it is the relay's answer, not its will.
    closed_here: AtomicBool,
}

impl Ending {
    fn ended(&self) {
        let _ = self.at.set(std::time::Instant::now());
    }

    fn closed_by_relay(&self) {
        if !self.closed_here.load(Ordering::SeqCst) && self.at.get().is_none() {
            self.by_relay.store(true, Ordering::SeqCst);
        }
        self.ended();
    }
}

/// How long the attempt `tries` of an outage waits past nostr-sdk's own
/// interval; `jitter` in [-1, 1].
fn hold_for(tries: u32, jitter: f64) -> Duration {
    if tries == 0 {
        return Duration::ZERO;
    }
    let step = OUTAGE_STEPS[(tries as usize - 1).min(OUTAGE_STEPS.len() - 1)];
    let spread = (step.as_secs_f64() / 5.0).max(1.0);
    let total = (step.as_secs_f64() + spread * jitter.clamp(-1.0, 1.0)).max(0.0);
    Duration::from_secs_f64(total).saturating_sub(RETRY_INTERVAL).min(MAX_HOLD)
}

/// A number in [-1, 1] that differs from one device and one moment to the
/// next, which is all a jitter needs.
fn jitter() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    (h.finish() % 2001) as f64 / 1000.0 - 1.0
}

/// The connections open now.
#[derive(Default)]
pub struct Sockets {
    open: Mutex<Vec<Weak<Socket>>>,
    /// Every relay a connection was made to: which connections call for a
    /// catch-up (`on_reconnect`).
    ever: Mutex<std::collections::HashSet<String>>,
    reconnected: Mutex<Option<Reconnected>>,
    /// The relays whose attempts are spaced out (`on_reconnect`'s pool),
    /// and the outage of each.
    governs: Mutex<Option<Governs>>,
    outages: Mutex<std::collections::HashMap<String, Outage>>,
    /// Bumped when the connections are made anew on purpose (a wake, a
    /// change of the way): the next attempt of every relay goes at once.
    quick: AtomicU64,
    quick_now: Notify,
    /// When the attempts were last let go at once (`go_quick_if_due`).
    quick_at: Mutex<Option<std::time::Instant>>,
    /// Pings the watch sent, and the sockets it closed (`watch`).
    watch_pings: AtomicU64,
    watch_closed: AtomicU64,
}

struct Socket {
    /// The relay it goes to, without its query (the app key) or a
    /// trailing slash: what `close_of` is asked by. Logged only so.
    relay: String,
    sink: Mutex<WebSocketSink>,
    /// Messages received, of any kind: a sign of life.
    heard: AtomicU64,
    /// When it last heard anything, or was made (`now_ms`).
    sign_at: AtomicU64,
    closed: AtomicBool,
    close: Notify,
    /// How it ended, shared with the outage of its relay.
    ending: Arc<Ending>,
}

/// A socket let go ended then at the latest: nostr-sdk may drop its
/// halves without reading the stream to its end (its sender failed).
impl Drop for Socket {
    fn drop(&mut self) {
        self.ending.ended();
    }
}

impl Socket {
    fn shut(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.close.notify_one();
    }

    fn gone() -> Error {
        Error::transport("the connection was closed: it went silent, or its way changed")
    }

    async fn ping(&self) -> Result<(), Error> {
        poll_fn(|cx| {
            let mut sink = self.sink.lock().expect("socket sink");
            ready!(sink.as_mut().poll_ready(cx))?;
            Poll::Ready(sink.as_mut().start_send(Message::Ping(PROBE.to_vec())))
        })
        .await?;
        poll_fn(|cx| self.sink.lock().expect("socket sink").as_mut().poll_flush(cx)).await
    }

    /// Whether it gives a sign of life within `patience` of a ping: a pong,
    /// or anything else it hears meanwhile. A ping that cannot even be sent
    /// in that time (the way is full) is none.
    async fn answers(&self, patience: Duration) -> bool {
        let before = self.heard.load(Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + patience;
        let pinged = tokio::time::timeout_at(deadline, self.ping()).await;
        if matches!(pinged, Ok(Ok(()))) {
            while tokio::time::Instant::now() < deadline {
                if self.heard.load(Ordering::SeqCst) != before {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.heard.load(Ordering::SeqCst) != before
    }
}

impl Sockets {
    fn live(&self) -> Vec<Arc<Socket>> {
        let mut open = self.open.lock().expect("sockets");
        open.retain(|s| s.strong_count() > 0);
        open.iter().filter_map(Weak::upgrade).collect()
    }

    /// `hook` is told the relay (`wss://host[:port][/path]`, as `base_of`
    /// writes it) of every connection made to a relay that had one before,
    /// and of the first connection of a relay when another relay was
    /// connected to before it: what the relay said while the link was
    /// down, or holds that a catch-up gone without it did not ask for, is a
    /// catch-up's to bring (a live subscription asks for nothing stored).
    /// Only the first connection of all is not told: the session's own
    /// catch-up follows it.
    pub fn on_reconnect(&self, hook: Reconnected) {
        *self.reconnected.lock().expect("sockets hook") = Some(hook);
    }

    /// `governs` says which relays have their attempts spaced out
    /// (`OUTAGE_STEPS`): those of the pool, not a peer's inbox relay held for
    /// one message, whose first attempt is never held anyway.
    pub fn space_out(&self, governs: Governs) {
        *self.governs.lock().expect("sockets governs") = Some(governs);
    }

    /// How long the next attempt of `relay` waits past nostr-sdk's own
    /// interval: nothing for the first connection, after a connection that
    /// lived [`LIVED_LONG`], or after the connections were made anew on
    /// purpose; after a connection that lived [`LIVED_SOME`] and ended with
    /// no close frame from the relay, the next step of its outage but no
    /// later than [`LINK_DROP_STEP`]; else the next step of its outage
    /// (an attempt that did not connect, a connection the relay closed, or
    /// one that lived less). The attempts that follow without connecting
    /// climb on from the step they reached.
    fn hold_of(&self, relay: &str) -> Duration {
        let governs = self.governs.lock().expect("sockets governs").clone();
        if !governs.is_some_and(|g| g(relay)) {
            return Duration::ZERO;
        }
        let quick = self.quick.load(Ordering::SeqCst);
        let mut outages = self.outages.lock().expect("sockets outages");
        let Some(o) = outages.get_mut(relay) else {
            outages.insert(relay.to_string(), Outage { tries: 0, last: None, quick });
            return Duration::ZERO;
        };
        if o.quick != quick {
            *o = Outage { tries: 0, last: None, quick };
            return Duration::ZERO;
        }
        if let Some(last) = o.last.take() {
            let lived = last.lived();
            if lived >= LIVED_LONG {
                o.tries = 0;
            } else if lived >= LIVED_SOME && !last.ending.by_relay.load(Ordering::SeqCst) {
                o.tries = o.tries.min(LINK_DROP_STEP - 1);
            }
        }
        o.tries = o.tries.saturating_add(1);
        hold_for(o.tries, jitter())
    }

    /// Waits the turn of `relay` (`hold_of`), cut short when the
    /// connections are made anew on purpose.
    async fn wait_turn(&self, relay: &str) {
        let hold = self.hold_of(relay);
        if hold.is_zero() {
            return;
        }
        let quick = self.quick.load(Ordering::SeqCst);
        let woken = self.quick_now.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if self.quick.load(Ordering::SeqCst) != quick {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(hold) => {}
            _ = woken => {}
        }
    }

    /// A connection to `relay` was made: what its socket records of its
    /// end, which the outage of the relay weighs at the next attempt.
    fn opened(&self, relay: &str) -> Arc<Ending> {
        let ending = Arc::new(Ending::default());
        if let Some(o) = self.outages.lock().expect("sockets outages").get_mut(relay) {
            o.last = Some(Last { at: std::time::Instant::now(), ending: ending.clone() });
        }
        ending
    }

    /// The connections are made anew on purpose: no attempt waits.
    fn go_quick(&self) {
        self.quick.fetch_add(1, Ordering::SeqCst);
        self.quick_now.notify_waiters();
    }

    /// `go_quick`, unless the attempts were let go at once less than
    /// [`QUICK_GAP`] before `now`: then they keep their place in the steps
    /// of the outage, and an attempt that waits its turn waits on. Whether
    /// they were let go.
    fn go_quick_if_due(&self, now: std::time::Instant) -> bool {
        {
            let mut at = self.quick_at.lock().expect("sockets quick_at");
            if at.is_some_and(|at| now.saturating_duration_since(at) < QUICK_GAP) {
                return false;
            }
            *at = Some(now);
        }
        self.go_quick();
        true
    }

    /// Puts a new connection on the list and gives back its halves, which
    /// end when the connection is closed from here. Its end is recorded in
    /// `ending`: a close frame read from the relay, an error or the end of
    /// the stream, a close from here, or the socket let go.
    fn keep(
        &self,
        relay: String,
        ending: Arc<Ending>,
        (sink, stream): (WebSocketSink, WebSocketStream),
    ) -> (WebSocketSink, WebSocketStream) {
        // The very first connection of all is the session's own catch-up's;
        // every other one calls for a catch-up: a connection made again,
        // and the first one of a relay that came up after another (the
        // catch-up of the start may have gone without it, and its live
        // subscriptions bring nothing it holds).
        let owed = {
            let mut ever = self.ever.lock().expect("sockets seen");
            let first_of_all = ever.is_empty();
            !ever.insert(relay.clone()) || !first_of_all
        };
        if owed {
            let hook = self.reconnected.lock().expect("sockets hook").clone();
            if let Some(hook) = hook {
                hook(&relay);
            }
        }
        let socket = Arc::new(Socket {
            relay,
            sink: Mutex::new(sink),
            heard: AtomicU64::new(0),
            sign_at: AtomicU64::new(now_ms()),
            closed: AtomicBool::new(false),
            close: Notify::new(),
            ending,
        });
        {
            let mut open = self.open.lock().expect("sockets");
            open.retain(|s| s.strong_count() > 0);
            open.push(Arc::downgrade(&socket));
        }
        let sink: WebSocketSink = Box::pin(Shared(socket.clone()));
        let stream = futures_util::stream::unfold(Some((stream, socket)), |state| async move {
            let (mut stream, socket) = state?;
            loop {
                tokio::select! {
                    biased;
                    _ = socket.close.notified() => {
                        socket.ending.ended();
                        return Some((Err(Socket::gone()), None));
                    }
                    item = stream.next() => {
                        let Some(item) = item else {
                            socket.ending.ended();
                            return None;
                        };
                        match &item {
                            Ok(Message::Close(_)) => socket.ending.closed_by_relay(),
                            Err(_) => socket.ending.ended(),
                            Ok(_) => {}
                        }
                        socket.heard.fetch_add(1, Ordering::SeqCst);
                        socket.sign_at.store(now_ms(), Ordering::SeqCst);
                        if matches!(&item, Ok(Message::Pong(payload)) if payload.as_slice() == PROBE) {
                            continue;
                        }
                        if let Some((size, limit)) = item.as_ref().ok().and_then(oversized) {
                            tracing::warn!(size, limit, "a relay sent a message over the limit: it is dropped");
                            continue;
                        }
                        return Some((item, Some((stream, socket))));
                    }
                }
            }
        });
        (sink, Box::pin(stream))
    }

    /// Asks every open connection for a sign of life and closes the ones
    /// that give none within `patience`. Returns how many were closed.
    pub async fn probe(&self, patience: Duration) -> usize {
        // A wake: a relay that waits its turn in an outage is tried at once,
        // unless the attempts went at once a moment ago (`QUICK_GAP`).
        self.go_quick_if_due(std::time::Instant::now());
        let checks = self.live().into_iter().map(|socket| async move {
            if socket.answers(patience).await {
                return false;
            }
            socket.shut();
            true
        });
        futures_util::future::join_all(checks).await.into_iter().filter(|closed| *closed).count()
    }

    /// Watches the life of the open sockets of the relays it governs
    /// (`space_out`; a peer's inbox relay, held for one message, is not
    /// watched) for as long as `sockets` is there: one that heard nothing
    /// for `liveness.tick` is sent a ping, and one that gives no sign within
    /// `liveness.patience` is closed — without letting the attempts go at
    /// once: the next one waits its turn of the outage. A stalled
    /// connection (no FIN, no RST, nothing passes) so lives about
    /// `tick + patience`, not the 55–110 s of the pings of `nostr-sdk`, and
    /// meanwhile every publish waited for its answer and every catch-up its
    /// whole time.
    ///
    /// A socket that hears anything costs nothing; an idle one a ping per
    /// tick. The watch wakes when the first socket may have been silent a
    /// tick, at most once a quarter of a tick, and does nothing while
    /// `paused` (the pool's silent mode) or with no socket open. The pool
    /// runs one and ends it with itself.
    pub async fn watch(sockets: Weak<Sockets>, paused: impl Fn() -> bool, liveness: Liveness) {
        let mut wait = liveness.tick;
        loop {
            tokio::time::sleep(wait).await;
            let Some(sockets) = sockets.upgrade() else { return };
            wait = if paused() { liveness.tick } else { sockets.look(liveness).await };
        }
    }

    /// One look of `watch`; how long until the next.
    async fn look(&self, liveness: Liveness) -> Duration {
        let governs = self.governs.lock().expect("sockets governs").clone();
        let Some(governs) = governs else { return liveness.tick };
        let tick = liveness.tick.as_millis() as u64;
        let now = now_ms();
        let mut next = liveness.tick;
        let mut silent = Vec::new();
        for socket in self.live() {
            if socket.closed.load(Ordering::SeqCst) || !governs(&socket.relay) {
                continue;
            }
            let quiet = now.saturating_sub(socket.sign_at.load(Ordering::SeqCst));
            if quiet >= tick {
                silent.push(socket);
            } else {
                next = next.min(Duration::from_millis(tick - quiet));
            }
        }
        let checks = silent.into_iter().map(|socket| async move {
            self.watch_pings.fetch_add(1, Ordering::SeqCst);
            if socket.answers(liveness.patience).await {
                return;
            }
            socket.shut();
            self.watch_closed.fetch_add(1, Ordering::SeqCst);
            eprintln!(
                "messenger relays: {} heard nothing for {} s and gave no sign to a ping: closed, connected again in its turn",
                socket.relay,
                (liveness.tick + liveness.patience).as_secs()
            );
        });
        futures_util::future::join_all(checks).await;
        next.max(liveness.tick / 4)
    }

    /// The pings the watch sent and the sockets it closed.
    #[cfg(test)]
    pub(crate) fn watched(&self) -> (u64, u64) {
        (self.watch_pings.load(Ordering::SeqCst), self.watch_closed.load(Ordering::SeqCst))
    }

    /// Closes every open connection: they are made anew, each the way the
    /// rule says now; at once, unless the attempts went at once a moment
    /// ago (`QUICK_GAP`): then each waits its turn of the outage.
    pub fn close_all(&self) {
        self.go_quick_if_due(std::time::Instant::now());
        for socket in self.live() {
            socket.shut();
        }
    }

    /// Closes the open connections to `relay` (`wss://host[:port][/path]`,
    /// as `base_of` writes it): `nostr-sdk` makes them anew, and signs in
    /// again. How many were closed.
    pub fn close_of(&self, relay: &str) -> usize {
        let relay = base_of(relay);
        self.go_quick();
        let mut closed = 0;
        for socket in self.live() {
            if socket.relay == relay {
                socket.shut();
                closed += 1;
            }
        }
        closed
    }

    pub fn count(&self) -> usize {
        self.live().len()
    }
}

/// A relay's address as sockets are compared by: without the query (the
/// app key), the fragment and a trailing slash, lower case.
pub(crate) fn base_of(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    base.trim().trim_end_matches('/').to_ascii_lowercase()
}

/// The size of a message past its limit, and the limit: a negentropy
/// message has [`MAX_NEGENTROPY_BYTES`], any other [`MAX_MESSAGE_BYTES`].
/// The direct way reads a message whole under the limits of the library,
/// so the cut is made here, before the message is parsed; a socket opened
/// through a bridge reads no message past [`MAX_BRIDGED_READ_BYTES`] at
/// all.
fn oversized(message: &Message) -> Option<(usize, usize)> {
    let (size, limit) = match message {
        Message::Text(text) if negentropy(text) => (text.len(), MAX_NEGENTROPY_BYTES),
        Message::Text(text) => (text.len(), MAX_MESSAGE_BYTES),
        Message::Binary(data) => (data.len(), MAX_MESSAGE_BYTES),
        _ => return None,
    };
    (size > limit).then_some((size, limit))
}

/// `["NEG-…", …]`: what a relay answers to `NEG-OPEN` and `NEG-MSG`.
fn negentropy(text: &str) -> bool {
    let rest = text.trim_start();
    rest.strip_prefix('[').is_some_and(|r| r.trim_start().starts_with("\"NEG-"))
}

/// What a socket opened here reads at most: a frame or a message past it
/// ends the connection with an error.
fn limits() -> WebSocketConfig {
    WebSocketConfig::default().max_message_size(Some(MAX_BRIDGED_READ_BYTES)).max_frame_size(Some(MAX_BRIDGED_READ_BYTES))
}

/// The sink of a kept connection, shared with [`Sockets::probe`], which
/// sends its pings through it.
struct Shared(Arc<Socket>);

impl Sink<Message> for Shared {
    type Error = Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Err(Socket::gone()));
        }
        self.0.sink.lock().expect("socket sink").as_mut().poll_ready(cx)
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Error> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err(Socket::gone());
        }
        if matches!(item, Message::Close(_)) {
            self.0.ending.closed_here.store(true, Ordering::SeqCst);
        }
        self.0.sink.lock().expect("socket sink").as_mut().start_send(item)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Err(Socket::gone()));
        }
        self.0.sink.lock().expect("socket sink").as_mut().poll_flush(cx)
    }

    // A connection closed from here is not waited on: a dead one would hold
    // the next attempt back for the whole timeout of `nostr-sdk`.
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        self.0.sink.lock().expect("socket sink").as_mut().poll_close(cx)
    }
}

impl BridgedTransport {
    async fn through_bridge(&self, url: &Url, host: &str) -> Connected {
        let (secure, port) = way_of(url)?;
        let stream = self.net.open(host, port).await.map_err(Error::transport)?;
        // The relay's own certificate is checked here, end to end: what the
        // bridge and the hub carry is this TLS, which they cannot open.
        websocket(url, host, secure, stream, Some(limits()), USER_AGENT).await
    }

    /// The direct way: the stream from this machine, the TLS of the
    /// messenger over it, whatever the default provider of the process is
    /// (`messenger_http::tls_config`: the hybrid post-quantum key exchange
    /// first). The reading limits of the library, as the transport of
    /// `nostr-sdk` had them: the cut is made by [`MAX_MESSAGE_BYTES`]. The
    /// messenger's name to a relay of the project alone
    /// ([`project_host`]).
    async fn directly(&self, url: &Url, host: &str) -> Connected {
        let (secure, port) = way_of(url)?;
        let stream = tokio_happy_eyeballs::connect(format!("{host}:{port}")).await.map_err(Error::transport)?;
        let agent = if project_host(&self.net, host) { USER_AGENT } else { FOREIGN_USER_AGENT };
        websocket(url, host, secure, stream, None, agent).await
    }
}

/// Whether `url` is a secure websocket's, and its port.
fn way_of(url: &Url) -> Result<(bool, u16), Error> {
    let secure = match url.scheme() {
        "wss" => true,
        "ws" => false,
        other => return Err(Error::transport(format!("not a websocket address: {other}"))),
    };
    Ok((secure, url.port_or_known_default().unwrap_or(if secure { 443 } else { 80 })))
}

/// The websocket of `url` over `stream`: TLS of the messenger
/// (`messenger_http::tls_config`) when `secure`, the relay's certificate
/// checked against the bundled roots.
async fn websocket<S>(url: &Url, host: &str, secure: bool, stream: S, config: Option<WebSocketConfig>, agent: &'static str) -> Connected
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut request = url.as_str().into_client_request().map_err(Error::transport)?;
    request.headers_mut().insert("user-agent", HeaderValue::from_static(agent));
    if !secure {
        let (socket, _) = tokio_tungstenite::client_async_with_config(request, stream, config).await.map_err(Error::transport)?;
        return Ok(halves(socket));
    }
    let tls = messenger_http::tls_config().map_err(Error::transport)?;
    // An address written as a number is named so, without its brackets.
    let name = ServerName::try_from(host.trim_start_matches('[').trim_end_matches(']').to_string()).map_err(Error::transport)?;
    let tls = TlsConnector::from(Arc::new(tls)).connect(name, stream).await.map_err(Error::transport)?;
    let (socket, _) = tokio_tungstenite::client_async_with_config(request, tls, config).await.map_err(Error::transport)?;
    Ok(halves(socket))
}

/// The two halves `nostr-sdk` wants, speaking its message type.
fn halves<S>(socket: tokio_tungstenite::WebSocketStream<S>) -> (WebSocketSink, WebSocketStream)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (tx, rx) = socket.split();
    let sink: WebSocketSink = Box::pin(Outgoing(tx));
    let stream: WebSocketStream = Box::pin(rx.filter_map(|item| async move {
        match item {
            Ok(message) => incoming(message).map(Ok),
            Err(e) => Some(Err(Error::transport(e))),
        }
    }));
    (sink, stream)
}

/// A message of the socket as `nostr-sdk` names it. A raw frame is never
/// handed out by a socket that reads whole messages.
fn incoming(message: WsMessage) -> Option<Message> {
    Some(match message {
        WsMessage::Text(text) => Message::Text(text.to_string()),
        WsMessage::Binary(data) => Message::Binary(data.to_vec()),
        WsMessage::Ping(data) => Message::Ping(data.to_vec()),
        WsMessage::Pong(data) => Message::Pong(data.to_vec()),
        WsMessage::Close(frame) => {
            Message::Close(frame.map(|f| CloseFrame { code: f.code.into(), reason: f.reason.to_string() }))
        }
        WsMessage::Frame(_) => return None,
    })
}

// Written out, not `sink_map_err`: that adapter panics when polled after an
// error, and `nostr-sdk` does poll (its issue 984).
struct Outgoing<S>(SplitSink<tokio_tungstenite::WebSocketStream<S>, WsMessage>);

impl<S: AsyncRead + AsyncWrite + Unpin> Sink<Message> for Outgoing<S> {
    type Error = Error;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.poll_ready_unpin(cx).map_err(Error::transport)
    }

    fn start_send(mut self: Pin<&mut Self>, item: Message) -> Result<(), Error> {
        self.0.start_send_unpin(item.into()).map_err(Error::transport)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.poll_flush_unpin(cx).map_err(Error::transport)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.0.poll_close_unpin(cx).map_err(Error::transport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(messages: Vec<Message>) -> (Arc<Sockets>, WebSocketStream) {
        let sockets = Arc::new(Sockets::default());
        let sink: WebSocketSink = Box::pin(futures_util::sink::drain().sink_map_err(|e: std::convert::Infallible| match e {}));
        let stream: WebSocketStream = Box::pin(futures_util::stream::iter(messages.into_iter().map(Ok)));
        let (_, stream) = sockets.keep("wss://relay.example".into(), Arc::default(), (sink, stream));
        (sockets, stream)
    }

    /// The last connection of `relay` lived `lived` and has ended, closed
    /// by the relay with a frame or not.
    fn ended(sockets: &Sockets, relay: &str, lived: Duration, by_relay: bool) {
        let ending = sockets.opened(relay);
        ending.by_relay.store(by_relay, Ordering::SeqCst);
        ending.ended();
        let mut outages = sockets.outages.lock().unwrap();
        let last = outages.get_mut(relay).unwrap().last.as_mut().unwrap();
        last.at = *ending.at.get().unwrap() - lived;
    }

    fn tries(sockets: &Sockets, relay: &str) -> u32 {
        sockets.outages.lock().unwrap()[relay].tries
    }

    /// The longest hold of the step `step` (counted from 1), its jitter included.
    fn longest_of(step: u32) -> Duration {
        hold_for(step, 1.0)
    }

    /// `["EVENT","s",{"content":"xxx…"}]` of `size` bytes.
    fn event_of(size: usize) -> String {
        let head = r#"["EVENT","s",{"content":""#;
        let tail = r#""}]"#;
        format!("{head}{}{tail}", "x".repeat(size - head.len() - tail.len()))
    }

    /// `["NEG-MSG","s","…"]` of `size` bytes, hex as a relay sends it.
    fn neg_of(size: usize) -> String {
        let head = r#"[ "NEG-MSG","s",""#;
        let tail = r#""]"#;
        format!("{head}{}{tail}", "ab".repeat((size - head.len() - tail.len()) / 2))
    }

    fn text(item: Option<Result<Message, Error>>) -> String {
        match item {
            Some(Ok(Message::Text(t))) => t,
            other => panic!("expected a text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_event_over_the_limit_is_dropped_and_the_connection_stays() {
        let fits = event_of(MAX_MESSAGE_BYTES);
        let (sockets, mut stream) = kept(vec![
            Message::Text(fits.clone()),
            Message::Text(event_of(300 * 1024)),
            Message::Binary(vec![0; MAX_MESSAGE_BYTES + 1]),
            Message::Text("after".into()),
        ]);
        assert_eq!(text(stream.next().await), fits, "a message at the limit passes");
        assert_eq!(text(stream.next().await), "after", "the one past it is dropped, the next one comes");
        assert!(stream.next().await.is_none());
        assert!(sockets.live().iter().all(|s| !s.closed.load(Ordering::SeqCst)), "nothing was closed");
    }

    #[tokio::test]
    async fn a_negentropy_list_of_a_megabyte_passes() {
        let list = neg_of(1024 * 1024);
        assert!(negentropy(&list));
        let (_, mut stream) = kept(vec![Message::Text(list.clone()), Message::Text(neg_of(MAX_NEGENTROPY_BYTES + 2)), Message::Text("after".into())]);
        assert_eq!(text(stream.next().await).len(), list.len(), "a NEG-MSG of 1 MiB is read");
        assert_eq!(text(stream.next().await), "after", "past its own limit a NEG-MSG is dropped too");
        assert!(!negentropy(&event_of(100)) && !negentropy(r#"["EVENT","NEG-"]"#));
        assert_eq!(oversized(&Message::Ping(vec![0; MAX_MESSAGE_BYTES + 1])), None, "control frames are the library's");
    }

    /// The direct way speaks the TLS of the messenger
    /// (`messenger_http::tls_config`), whatever the default of the process
    /// is: it offers the hybrid first, and the relay agrees on it (the
    /// connection then stops at the certificate of the test server). The
    /// default of another provider is `tests/direct_tls.rs`, a process of
    /// its own.
    #[tokio::test]
    async fn the_direct_websocket_of_a_relay_offers_the_hybrid_first() {
        let (addr, server) = client_tls::testing::serve(client_tls::testing::hybrid_server());
        let url = Url::parse(&format!("wss://{addr}")).unwrap();
        assert!(BridgedTransport::new(Net::new()).connect(&url, None).await.is_err(), "no root signs the test server");
        let server = tokio::task::spawn_blocking(move || server.join().unwrap()).await.unwrap();
        assert_eq!(server.side.group, Some(rustls::NamedGroup::X25519MLKEM768));
        assert_eq!(server.hello.unwrap().groups, client_tls::GROUPS);
    }

    /// What a relay is told of the client (`User-Agent`): a relay of the
    /// project hears the messenger's name; any other relay what the
    /// transport of `nostr-sdk` always told it, so that no new mark tells
    /// a client of Veydan to a stranger's relay.
    #[tokio::test]
    async fn the_name_of_the_client_goes_to_the_relays_of_the_project_alone() {
        use tokio::io::AsyncReadExt;
        let net = Net::new();
        let hosts = std::collections::BTreeSet::from(["localhost".to_string()]);
        net.configure(messenger_vlink::NetConfig { active: false, hosts, bridges: vec![] }).await.unwrap();
        let transport = BridgedTransport::new(net);
        for (host, told) in [("127.0.0.1", FOREIGN_USER_AGENT), ("localhost", USER_AGENT)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..n]);
                }
                String::from_utf8_lossy(&request).to_ascii_lowercase()
            });
            let url = Url::parse(&format!("ws://{host}:{port}")).unwrap();
            assert!(transport.connect(&url, None).await.is_err(), "the server answers nothing");
            let request = server.await.unwrap();
            assert!(request.contains(&format!("user-agent: {}\r\n", told.to_ascii_lowercase())), "{host}: {request}");
        }
        assert!(project_host(&Net::new(), "relay.veydan.net") && project_host(&Net::new(), "veydan.net"));
        assert!(!project_host(&Net::new(), "veydan.net.example") && !project_host(&Net::new(), "notveydan.net"));
        // What nostr-sdk tells: its name and the version the lock holds.
        let lock = include_str!("../../Cargo.lock");
        let at = lock.find("name = \"nostr-sdk\"\nversion = \"").expect("nostr-sdk in the lock") + "name = \"nostr-sdk\"\nversion = \"".len();
        let version = &lock[at..at + lock[at..].find('"').unwrap()];
        assert_eq!(FOREIGN_USER_AGENT, format!("nostr-sdk/{version}"));
    }

    #[test]
    fn a_socket_opened_here_reads_past_the_limits_and_no_further() {
        let config = limits();
        assert_eq!(config.max_message_size, Some(MAX_BRIDGED_READ_BYTES));
        assert_eq!(config.max_frame_size, Some(MAX_BRIDGED_READ_BYTES));
    }

    /// The attempts of one outage wait longer each time, with a jitter;
    /// the first never waits past nostr-sdk's own interval by more than a
    /// second, and none past the bound.
    #[test]
    fn the_attempts_of_an_outage_are_spaced_out() {
        assert_eq!(hold_for(0, 1.0), Duration::ZERO);
        assert_eq!(hold_for(1, -1.0), Duration::ZERO);
        assert_eq!(hold_for(1, 1.0), Duration::from_secs(1));
        assert_eq!(hold_for(2, 0.0), Duration::from_secs(3));
        assert_eq!(hold_for(3, 0.0), Duration::from_secs(9));
        assert_eq!(hold_for(4, 0.0), Duration::from_secs(27));
        assert_eq!(hold_for(5, 0.0), Duration::from_secs(57));
        assert_eq!(hold_for(40, 1.0), Duration::from_secs(69));
        assert_eq!(hold_for(40, -1.0), Duration::from_secs(45));
        assert!(hold_for(40, 1.0) <= MAX_HOLD);
        let spread: std::collections::HashSet<u128> = (0..50).map(|_| hold_for(5, jitter()).as_millis()).collect();
        assert!(spread.len() > 1, "the jitter differs");
    }

    /// A relay's first connection is not held; the attempts after a short
    /// one are, more each time; a connection that lived long starts the
    /// steps again, and so do the connections made anew on purpose (a wake).
    #[test]
    fn an_outage_is_counted_per_relay_and_reset() {
        let sockets = Sockets::default();
        let relay = "ws://r.example";
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "not governed");
        sockets.space_out(Arc::new(|r: &str| r == "ws://r.example"));
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "the first connection");
        sockets.opened(relay);
        assert!(sockets.hold_of(relay) <= Duration::from_secs(1), "the first retry");
        assert!(sockets.hold_of(relay) >= Duration::from_secs(1), "the second");
        assert!(sockets.hold_of(relay) >= Duration::from_secs(6), "the third");
        sockets.go_quick();
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "made anew on purpose");
        ended(&sockets, relay, LIVED_LONG + Duration::from_secs(1), false);
        assert!(sockets.hold_of(relay) <= Duration::from_secs(1), "after a connection that lived long");
        assert_eq!(sockets.hold_of("ws://other.example"), Duration::ZERO, "another relay is not governed");
    }

    /// A connection that lived `LIVED_SOME` and ended with no close frame
    /// from the relay (the link dropped it) is followed by an attempt held
    /// no longer than the third step, however far the outage had climbed
    /// and however often it comes again; attempts that then do not connect
    /// climb on from there.
    #[test]
    fn a_connection_the_link_dropped_is_followed_by_the_third_step_at_the_most() {
        let sockets = Sockets::default();
        let relay = "ws://r.example";
        sockets.space_out(Arc::new(|_: &str| true));
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "the first connection");
        for i in 0..6 {
            ended(&sockets, relay, LIVED_SOME + Duration::from_secs(1), false);
            let hold = sockets.hold_of(relay);
            assert!(hold <= longest_of(LINK_DROP_STEP), "drop {i}: {hold:?}");
            assert_eq!(tries(&sockets, relay), (i + 1).min(LINK_DROP_STEP), "drop {i}");
        }
        // Nothing connects now: the steps go on from the third.
        assert!(sockets.hold_of(relay) >= hold_for(4, -1.0), "the fourth step");
        assert!(sockets.hold_of(relay) >= hold_for(5, -1.0), "the fifth step");
        assert!(sockets.hold_of(relay) >= hold_for(5, -1.0), "and on");
        // A connection that worked, dropped by the link, holds the next
        // attempt to the third step again.
        ended(&sockets, relay, Duration::from_secs(40), false);
        assert!(sockets.hold_of(relay) <= longest_of(LINK_DROP_STEP));
        assert_eq!(tries(&sockets, relay), LINK_DROP_STEP);
        // And one that lived long starts the steps again.
        ended(&sockets, relay, LIVED_LONG, false);
        assert!(sockets.hold_of(relay) <= Duration::from_secs(1));
        assert_eq!(tries(&sockets, relay), 1);
    }

    /// The relay's will, a link that cannot hold a connection, and a relay
    /// that cannot be reached climb the steps to the last one: a connection
    /// the relay closed with a frame (any code), one that lived under
    /// `LIVED_SOME` with no frame, attempts that never connect.
    #[test]
    fn the_relay_closing_a_short_connection_and_no_connection_climb_to_the_last_step() {
        let cases: [(&str, Option<(Duration, bool)>); 4] = [
            ("closed by the relay after 40 s", Some((Duration::from_secs(40), true))),
            ("closed by the relay at once", Some((Duration::ZERO, true))),
            ("dropped under LIVED_SOME", Some((LIVED_SOME - Duration::from_secs(1), false))),
            ("never connected", None),
        ];
        for (case, end) in cases {
            let sockets = Sockets::default();
            let relay = "ws://r.example";
            sockets.space_out(Arc::new(|_: &str| true));
            assert_eq!(sockets.hold_of(relay), Duration::ZERO, "{case}: the first connection");
            for i in 1..=OUTAGE_STEPS.len() as u32 + 1 {
                if let Some((lived, by_relay)) = end {
                    ended(&sockets, relay, lived, by_relay);
                }
                let hold = sockets.hold_of(relay);
                assert_eq!(tries(&sockets, relay), i, "{case}: attempt {i}");
                assert!(hold >= hold_for(i, -1.0), "{case}: attempt {i}: {hold:?}");
            }
            assert!(sockets.hold_of(relay) >= hold_for(OUTAGE_STEPS.len() as u32, -1.0), "{case}: the last step");
            // A connection that lived long ends the outage, however it ended.
            ended(&sockets, relay, LIVED_LONG, end.is_some_and(|(_, by_relay)| by_relay));
            assert!(sockets.hold_of(relay) <= Duration::from_secs(1), "{case}: after a connection that lived long");
        }
    }

    /// Through a real socket: a server that drops the TCP connection with
    /// no close frame is the link (the next attempt held to the third step
    /// once the connection worked `LIVED_SOME`); one that sends a close
    /// frame first is the relay (the steps go on). The connection is not
    /// kept open for `LIVED_SOME`: its start is moved back once it ended.
    #[tokio::test]
    async fn the_end_of_a_real_socket_tells_the_link_from_the_relay() {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame as WsCloseFrame;
        for (case, with_frame) in [("a dead socket", false), ("a close frame", true)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (cut_tx, cut_rx) = tokio::sync::oneshot::channel::<()>();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                cut_rx.await.unwrap();
                if with_frame {
                    let frame = WsCloseFrame { code: CloseCode::Again, reason: "later".into() };
                    ws.send(WsMessage::Close(Some(frame))).await.unwrap();
                }
                // Dropped: the TCP connection ends, with or without the frame.
            });
            let transport = BridgedTransport::new(Net::new());
            let sockets = transport.sockets();
            sockets.space_out(Arc::new(|_: &str| true));
            let url = Url::parse(&format!("ws://127.0.0.1:{port}")).unwrap();
            let relay = base_of(url.as_str());
            let (_sink, mut stream) = transport.connect(&url, None).await.expect("connected");
            // The outage had climbed to its fourth step before this connection.
            sockets.outages.lock().unwrap().get_mut(&relay).unwrap().tries = 4;
            cut_tx.send(()).unwrap();
            let last = tokio::time::timeout(Duration::from_secs(10), async {
                let mut last = None;
                while let Some(item) = stream.next().await {
                    let close = matches!(item, Ok(Message::Close(_)));
                    let failed = item.is_err();
                    last = Some(item);
                    if close || failed {
                        break;
                    }
                }
                last
            })
            .await
            .expect("the end of the connection is seen");
            server.await.unwrap();
            assert_eq!(matches!(last, Some(Ok(Message::Close(_)))), with_frame, "{case}: {last:?}");
            {
                let mut outages = sockets.outages.lock().unwrap();
                let last = outages.get_mut(&relay).unwrap().last.as_mut().unwrap();
                assert!(last.ending.at.get().is_some(), "{case}: its end is recorded");
                assert_eq!(last.ending.by_relay.load(Ordering::SeqCst), with_frame, "{case}");
                last.at -= LIVED_SOME + Duration::from_secs(1);
            }
            let hold = sockets.hold_of(&relay);
            if with_frame {
                assert_eq!(tries(&sockets, &relay), 5, "{case}: the steps go on");
                assert!(hold >= hold_for(5, -1.0), "{case}: {hold:?}");
            } else {
                assert_eq!(tries(&sockets, &relay), LINK_DROP_STEP, "{case}: held to the third step");
                assert!(hold <= longest_of(LINK_DROP_STEP), "{case}: {hold:?}");
            }
        }
    }

    /// Changes of the network at 0, 5, 10 and 15 s (`close_all`, a wake's
    /// `probe`): the first lets the attempts go at once; the next ones,
    /// within `QUICK_GAP`, leave each relay's attempt its place in the
    /// steps of the outage, more each time; one past the gap lets them go
    /// at once again. Each change follows a connection made after the one
    /// before (`opened`), which lived seconds.
    #[test]
    fn the_attempts_go_at_once_at_most_once_in_a_gap() {
        let sockets = Sockets::default();
        let relay = "ws://r.example";
        sockets.space_out(Arc::new(|r: &str| r == "ws://r.example"));
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "the first connection");
        sockets.opened(relay);
        let t0 = std::time::Instant::now();
        assert!(sockets.go_quick_if_due(t0), "the first change");
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "goes at once");
        sockets.opened(relay);
        assert!(!sockets.go_quick_if_due(t0 + Duration::from_secs(5)), "the second, 5 s later");
        assert!(sockets.hold_of(relay) <= Duration::from_secs(1), "the first step: 3 ±1 s with nostr-sdk's own");
        sockets.opened(relay);
        assert!(!sockets.go_quick_if_due(t0 + Duration::from_secs(10)));
        let second = sockets.hold_of(relay);
        assert!(second >= Duration::from_millis(1800) && second <= Duration::from_millis(4200), "the second step: {second:?}");
        sockets.opened(relay);
        assert!(!sockets.go_quick_if_due(t0 + Duration::from_secs(15)));
        assert!(sockets.hold_of(relay) >= Duration::from_millis(6600), "the third step");
        sockets.opened(relay);
        assert!(sockets.go_quick_if_due(t0 + QUICK_GAP), "past the gap");
        assert_eq!(sockets.hold_of(relay), Duration::ZERO, "at once again");
        assert!(!sockets.go_quick_if_due(t0 + QUICK_GAP + Duration::from_secs(1)), "the gap counts from the last that went");
    }

    /// An attempt that waits its turn is let go by a change that lets the
    /// attempts go at once, and not by one within the gap.
    #[tokio::test]
    async fn a_waiting_attempt_is_let_go_only_by_a_quick_that_is_due() {
        let sockets = Arc::new(Sockets::default());
        let relay = "ws://r.example";
        sockets.space_out(Arc::new(|r: &str| r == "ws://r.example"));
        sockets.hold_of(relay);
        sockets.opened(relay);
        let t0 = std::time::Instant::now();
        assert!(sockets.go_quick_if_due(t0));
        sockets.hold_of(relay);
        for _ in 0..4 {
            sockets.opened(relay);
            sockets.hold_of(relay);
        }
        sockets.opened(relay);
        // The fifth step of the outage: 57 ±12 s past nostr-sdk's own.
        let waiting = tokio::spawn({
            let sockets = sockets.clone();
            async move { sockets.wait_turn(relay).await }
        });
        tokio::task::yield_now().await;
        assert!(!sockets.go_quick_if_due(t0 + Duration::from_secs(5)));
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "a change within the gap lets it wait on");
        assert!(sockets.go_quick_if_due(t0 + QUICK_GAP));
        tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("let go at once").unwrap();
    }
}
