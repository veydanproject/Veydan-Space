// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A WebSocket proxy between one device and the relay, with the knobs a
//! probe turns to make the network misbehave.
//!
//! Every connection the device opens to the proxy gets one connection of
//! its own to the relay. Text frames are looked at on the way (the knobs,
//! the counters, the REQs seen); binary frames go through as they are.
//! Pings are answered by the websocket layer at each hop and not carried
//! further, so a muted proxy still answers the pings of the device: that
//! is the relay that is "connected but not answering". When either side
//! closes, the other is closed.
//!
//! The knobs are transparent by default and may be turned at any time;
//! they act on every connection, the ones open now and the later ones.

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

/// Which way a frame goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// From the device to the relay.
    ToRelay,
    /// From the relay to the device.
    ToClient,
}

/// A test on the text of a frame: true drops it.
pub type FramePredicate = Box<dyn Fn(&str) -> bool + Send + Sync>;

struct Rule {
    dir: Direction,
    pred: FramePredicate,
    /// Dropped once, then the rule is gone.
    once: bool,
}

/// A REQ the device sent, as the proxy saw it.
#[derive(Clone, Debug, Serialize)]
pub struct SeenSub {
    /// The connection it came on (counted from 1 for each proxy).
    pub conn: u64,
    pub id: String,
    /// The filters of the REQ, as a JSON array.
    pub filters: Value,
    /// Milliseconds since the proxy started.
    pub at_ms: u64,
    /// A CLOSE for it came from the device afterwards.
    pub closed: bool,
}

impl SeenSub {
    /// Whether one of its filters asks for `kind`.
    pub fn asks_kind(&self, kind: u16) -> bool {
        self.filters.as_array().is_some_and(|fs| {
            fs.iter().any(|f| {
                f["kinds"]
                    .as_array()
                    .is_some_and(|ks| ks.iter().any(|k| k.as_u64() == Some(kind as u64)))
            })
        })
    }
}

#[derive(Default)]
struct Counters {
    connections: AtomicU64,
    frames_to_relay: AtomicU64,
    frames_to_client: AtomicU64,
    reqs: AtomicU64,
    events_to_client: AtomicU64,
    event_bytes_to_client: AtomicU64,
    dropped: AtomicU64,
    muted: AtomicU64,
    injected: AtomicU64,
}

/// The counters of a proxy at one moment, for the report.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct CounterSnapshot {
    pub connections: u64,
    pub frames_to_relay: u64,
    pub frames_to_client: u64,
    pub reqs: u64,
    pub events_to_client: u64,
    /// The bytes of the text of those EVENT frames.
    pub event_bytes_to_client: u64,
    pub dropped: u64,
    pub muted: u64,
    pub injected: u64,
}

enum Mute {
    Off,
    On,
    Until(Instant),
}

/// What the stand can hand to one open connection.
struct Conn {
    id: u64,
    to_client: mpsc::UnboundedSender<(Instant, Message)>,
    to_relay: mpsc::UnboundedSender<Message>,
    /// Drops both TCP connections of it, with no close frame either way.
    cut: Arc<Notify>,
}

struct Shared {
    upstream: String,
    started: Instant,
    counters: Counters,
    mute: Mutex<Mute>,
    delay: Mutex<Duration>,
    rules: Mutex<Vec<Rule>>,
    subs: Mutex<Vec<SeenSub>>,
    conns: Mutex<Vec<Conn>>,
    next_conn: AtomicU64,
}

pub struct Proxy {
    url: String,
    shared: Arc<Shared>,
    accept: JoinHandle<()>,
}

impl Proxy {
    /// A proxy on a free port of the loopback, forwarding to `upstream`.
    pub async fn start(upstream: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ws://{}", listener.local_addr()?);
        let shared = Arc::new(Shared {
            upstream: upstream.to_string(),
            started: Instant::now(),
            counters: Counters::default(),
            mute: Mutex::new(Mute::Off),
            delay: Mutex::new(Duration::ZERO),
            rules: Mutex::default(),
            subs: Mutex::default(),
            conns: Mutex::default(),
            next_conn: AtomicU64::new(1),
        });
        let accept = tokio::spawn({
            let shared = shared.clone();
            async move {
                while let Ok((tcp, _)) = listener.accept().await {
                    tokio::spawn(serve(shared.clone(), tcp));
                }
            }
        });
        Ok(Self {
            url,
            shared,
            accept,
        })
    }

    /// The URL a device takes as its relay.
    pub fn url(&self) -> &str {
        &self.url
    }

    // ─── Knobs ───────────────────────────────────────────────────────────

    /// Swallows every frame from the relay while on; the sockets stay open
    /// and what the device sends still reaches the relay.
    pub fn mute(&self, on: bool) {
        *self.shared.mute.lock().unwrap() = if on { Mute::On } else { Mute::Off };
    }

    /// Mutes for `d` from now, then lets frames through again by itself.
    pub fn mute_for(&self, d: Duration) {
        *self.shared.mute.lock().unwrap() = Mute::Until(Instant::now() + d);
    }

    /// Holds every frame from the relay back by `d` (order kept); zero
    /// turns it off. A frame already waiting keeps the delay it got.
    pub fn delay(&self, d: Duration) {
        *self.shared.delay.lock().unwrap() = d;
    }

    /// Drops every frame going `dir` whose text `pred` takes, until
    /// `clear_rules`.
    pub fn drop_frames(&self, dir: Direction, pred: FramePredicate) {
        self.shared.rules.lock().unwrap().push(Rule {
            dir,
            pred,
            once: false,
        });
    }

    /// Drops the next frame going `dir` whose text `pred` takes, then no more.
    pub fn drop_once(&self, dir: Direction, pred: FramePredicate) {
        self.shared.rules.lock().unwrap().push(Rule {
            dir,
            pred,
            once: true,
        });
    }

    /// Drops every EVENT from the relay that carries the event `id` (hex).
    pub fn drop_event_id(&self, id: &str) {
        let id = id.to_ascii_lowercase();
        self.drop_frames(
            Direction::ToClient,
            Box::new(move |t| event_of(t).is_some_and(|e| e["id"] == id.as_str())),
        );
    }

    /// Drops the next EVENT from the relay of `kind`, once.
    pub fn drop_next_event_of_kind(&self, kind: u16) {
        self.drop_once(
            Direction::ToClient,
            Box::new(move |t| event_of(t).is_some_and(|e| e["kind"].as_u64() == Some(kind as u64))),
        );
    }

    /// Drops every EVENT from the relay of `kind` made before `created_at`
    /// (unix seconds): what a device would see of a relay whose term took
    /// them, when the relay itself is not to be touched.
    pub fn drop_events_of_kind_older_than(&self, kind: u16, created_at: u64) {
        self.drop_frames(
            Direction::ToClient,
            Box::new(move |t| {
                event_of(t).is_some_and(|e| {
                    e["kind"].as_u64() == Some(kind as u64)
                        && e["created_at"].as_u64().is_some_and(|c| c < created_at)
                })
            }),
        );
    }

    /// Forgets every drop rule.
    pub fn clear_rules(&self) {
        self.shared.rules.lock().unwrap().clear();
    }

    /// Sends `text` to the device on every open connection, as if the relay
    /// had said it (`["CLOSED","<sub>","error: …"]`). Returns how many
    /// connections it went to.
    pub fn inject_to_client(&self, text: &str) -> usize {
        let now = Instant::now();
        self.each_conn(|c| c.to_client.send((now, Message::text(text))).is_ok())
    }

    /// Sends `text` to the relay on every open connection, as if the device
    /// had said it (`["CLOSE","<sub>"]`, so the relay really stops a
    /// subscription the device still counts on).
    pub fn inject_to_relay(&self, text: &str) -> usize {
        self.each_conn(|c| c.to_relay.send(Message::text(text)).is_ok())
    }

    /// Closes every open connection with `code` towards the device (1013:
    /// try again later) and a normal close towards the relay. The device
    /// may connect again at once; the proxy takes it.
    pub fn close_all(&self, code: u16) -> usize {
        let conns = std::mem::take(&mut *self.shared.conns.lock().unwrap());
        let now = Instant::now();
        for c in &conns {
            let frame = CloseFrame {
                code: CloseCode::from(code),
                reason: "stand".into(),
            };
            let _ = c.to_client.send((now, Message::Close(Some(frame))));
            let _ = c.to_relay.send(Message::Close(None));
        }
        conns.len()
    }

    /// Drops the TCP connections of every open connection, towards the
    /// device and towards the relay, with no close frame either way: a link
    /// that dropped, as the device sees it (an error or the end of its
    /// stream, not the relay's word). The device may connect again at once;
    /// the proxy takes it.
    pub fn cut_all(&self) -> usize {
        let conns = std::mem::take(&mut *self.shared.conns.lock().unwrap());
        for c in &conns {
            c.cut.notify_one();
        }
        conns.len()
    }

    fn each_conn(&self, mut send: impl FnMut(&Conn) -> bool) -> usize {
        let conns = self.shared.conns.lock().unwrap();
        let mut n = 0;
        for c in conns.iter() {
            if send(c) {
                n += 1;
                self.shared
                    .counters
                    .injected
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        n
    }

    // ─── What was seen ───────────────────────────────────────────────────

    /// The REQs the device sent, oldest first.
    pub fn subscriptions(&self) -> Vec<SeenSub> {
        self.shared.subs.lock().unwrap().clone()
    }

    /// How many connections are open now.
    pub fn open_connections(&self) -> usize {
        self.shared.conns.lock().unwrap().len()
    }

    pub fn counters(&self) -> CounterSnapshot {
        let c = &self.shared.counters;
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        CounterSnapshot {
            connections: get(&c.connections),
            frames_to_relay: get(&c.frames_to_relay),
            frames_to_client: get(&c.frames_to_client),
            reqs: get(&c.reqs),
            events_to_client: get(&c.events_to_client),
            event_bytes_to_client: get(&c.event_bytes_to_client),
            dropped: get(&c.dropped),
            muted: get(&c.muted),
            injected: get(&c.injected),
        }
    }
}

impl Proxy {
    /// Takes no connection any more and closes the open ones (1001: going
    /// away). The counters stay readable.
    pub fn shutdown(&self) {
        self.accept.abort();
        self.close_all(1001);
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The event an `["EVENT", <sub>, {…}]` frame from the relay carries.
pub fn event_of(text: &str) -> Option<Value> {
    if !text.starts_with("[\"EVENT\"") {
        return None;
    }
    let mut v: Value = serde_json::from_str(text).ok()?;
    let event = v.get_mut(2)?.take();
    event.is_object().then_some(event)
}

impl Shared {
    fn ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Whether a frame going `dir` is to be dropped by a rule.
    fn dropped(&self, dir: Direction, text: &str) -> bool {
        let mut rules = self.rules.lock().unwrap();
        let Some(i) = rules.iter().position(|r| r.dir == dir && (r.pred)(text)) else {
            return false;
        };
        if rules[i].once {
            rules.remove(i);
        }
        self.counters.dropped.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn muted(&self) -> bool {
        let mut mute = self.mute.lock().unwrap();
        let on = match *mute {
            Mute::Off => false,
            Mute::On => true,
            Mute::Until(t) if Instant::now() < t => true,
            Mute::Until(_) => {
                *mute = Mute::Off;
                false
            }
        };
        if on {
            self.counters.muted.fetch_add(1, Ordering::Relaxed);
        }
        on
    }

    /// Notes what the device asks for: a REQ's id and filters, a CLOSE.
    fn saw_from_client(&self, conn: u64, text: &str) {
        let is_req = text.starts_with("[\"REQ\"");
        if !is_req && !text.starts_with("[\"CLOSE\"") {
            return;
        }
        let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let Some(id) = parts.get(1).and_then(Value::as_str).map(str::to_string) else {
            return;
        };
        let mut subs = self.subs.lock().unwrap();
        if is_req {
            self.counters.reqs.fetch_add(1, Ordering::Relaxed);
            let filters = Value::Array(parts[2..].to_vec());
            subs.push(SeenSub {
                conn,
                id,
                filters,
                at_ms: self.ms(),
                closed: false,
            });
        } else if let Some(s) = subs.iter_mut().rev().find(|s| s.conn == conn && s.id == id) {
            s.closed = true;
        }
    }

    fn forget(&self, conn: u64) {
        self.conns.lock().unwrap().retain(|c| c.id != conn);
    }
}

/// One connection of the device: a connection to the relay of its own, and
/// four loops between them (two readers, two writers), all ended by a close
/// from either side.
async fn serve(shared: Arc<Shared>, tcp: TcpStream) {
    let Ok(client) = tokio_tungstenite::accept_async(tcp).await else {
        return;
    };
    let (mut c_tx, mut c_rx) = client.split();
    let upstream = match tokio_tungstenite::connect_async(shared.upstream.as_str()).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            eprintln!("stand proxy: the relay was not reached: {e}");
            let frame = CloseFrame {
                code: CloseCode::Error,
                reason: "relay unreachable".into(),
            };
            let _ = c_tx.send(Message::Close(Some(frame))).await;
            return;
        }
    };
    let (mut u_tx, mut u_rx) = upstream.split();
    let id = shared.next_conn.fetch_add(1, Ordering::Relaxed);
    shared.counters.connections.fetch_add(1, Ordering::Relaxed);
    let (to_client, mut to_client_rx) = mpsc::unbounded_channel::<(Instant, Message)>();
    let (to_relay, mut to_relay_rx) = mpsc::unbounded_channel::<Message>();
    let cut = Arc::new(Notify::new());
    shared.conns.lock().unwrap().push(Conn {
        id,
        to_client: to_client.clone(),
        to_relay: to_relay.clone(),
        cut: cut.clone(),
    });

    let from_client = {
        let (shared, to_relay) = (shared.clone(), to_relay.clone());
        async move {
            while let Some(Ok(msg)) = c_rx.next().await {
                match msg {
                    Message::Text(text) => {
                        shared
                            .counters
                            .frames_to_relay
                            .fetch_add(1, Ordering::Relaxed);
                        shared.saw_from_client(id, text.as_str());
                        if !shared.dropped(Direction::ToRelay, text.as_str()) {
                            let _ = to_relay.send(Message::Text(text));
                        }
                    }
                    Message::Binary(b) => {
                        shared
                            .counters
                            .frames_to_relay
                            .fetch_add(1, Ordering::Relaxed);
                        let _ = to_relay.send(Message::Binary(b));
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }
            let _ = to_relay.send(Message::Close(None));
        }
    };
    let from_relay = {
        let (shared, to_client) = (shared.clone(), to_client.clone());
        async move {
            while let Some(Ok(msg)) = u_rx.next().await {
                let text = match &msg {
                    Message::Text(t) => Some(t.as_str()),
                    Message::Binary(_) => None,
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => continue,
                };
                if shared.muted() {
                    continue;
                }
                if let Some(text) = text {
                    if shared.dropped(Direction::ToClient, text) {
                        continue;
                    }
                    if text.starts_with("[\"EVENT\"") {
                        shared
                            .counters
                            .events_to_client
                            .fetch_add(1, Ordering::Relaxed);
                        shared
                            .counters
                            .event_bytes_to_client
                            .fetch_add(text.len() as u64, Ordering::Relaxed);
                    }
                }
                shared
                    .counters
                    .frames_to_client
                    .fetch_add(1, Ordering::Relaxed);
                let release = Instant::now() + *shared.delay.lock().unwrap();
                let _ = to_client.send((release, msg));
            }
            let _ = to_client.send((Instant::now(), Message::Close(None)));
        }
    };
    // The proxy's own senders go, so that a writer ends with its readers
    // when no knob holds the connection any more.
    drop((to_client, to_relay));
    let write_client = async move {
        while let Some((release, msg)) = to_client_rx.recv().await {
            tokio::time::sleep_until(release.into()).await;
            let close = matches!(msg, Message::Close(_));
            if c_tx.send(msg).await.is_err() || close {
                break;
            }
        }
        let _ = c_tx.close().await;
    };
    let write_relay = async move {
        while let Some(msg) = to_relay_rx.recv().await {
            let close = matches!(msg, Message::Close(_));
            if u_tx.send(msg).await.is_err() || close {
                break;
            }
        }
        let _ = u_tx.close().await;
    };
    // A cut drops the four loops and with them both sockets: the TCP
    // connections end with no close frame.
    tokio::select! {
        _ = async {
            tokio::join!(
                async {
                    from_client.await;
                },
                async {
                    from_relay.await;
                },
                write_client,
                write_relay
            )
        } => {}
        _ = cut.notified() => {}
    }
    shared.forget(id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::StandRelay;
    use nostr::event::FinalizeEvent;
    use nostr::prelude::{EventBuilder, Keys, Kind};

    type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

    async fn client(proxy: &Proxy) -> Ws {
        tokio_tungstenite::connect_async(proxy.url())
            .await
            .unwrap()
            .0
    }

    /// The next text frame within `ms`, or `None`.
    async fn next_text(ws: &mut Ws, ms: u64) -> Option<String> {
        loop {
            match tokio::time::timeout(Duration::from_millis(ms), ws.next()).await {
                Ok(Some(Ok(Message::Text(t)))) => return Some(t.as_str().to_string()),
                Ok(Some(Ok(Message::Close(f)))) => {
                    return Some(format!(
                        "close {}",
                        f.map(|f| u16::from(f.code)).unwrap_or(0)
                    ))
                }
                Ok(Some(Ok(_))) => continue,
                _ => return None,
            }
        }
    }

    async fn note(relay: &StandRelay, text: &str) -> String {
        let event = EventBuilder::new(Kind::TextNote, text)
            .finalize(&Keys::generate())
            .unwrap();
        let id = event.id.to_hex();
        relay.publish(event).await.unwrap();
        id
    }

    #[tokio::test]
    async fn the_knobs_act_on_what_the_relay_sends() {
        let relay = StandRelay::start().await;
        let proxy = Proxy::start(relay.url()).await.unwrap();
        let first = note(&relay, "one").await;
        let second = note(&relay, "two").await;

        // A REQ is seen with its filters; one event dropped by id.
        proxy.drop_event_id(&first);
        let mut ws = client(&proxy).await;
        ws.send(Message::text(r#"["REQ","s1",{"kinds":[1]}]"#))
            .await
            .unwrap();
        let got = next_text(&mut ws, 2000).await.unwrap();
        assert!(got.contains(&second), "{got}");
        assert!(next_text(&mut ws, 2000)
            .await
            .unwrap()
            .starts_with("[\"EOSE\""));
        let subs = proxy.subscriptions();
        assert_eq!(
            (subs.len(), subs[0].id.as_str(), subs[0].asks_kind(1)),
            (1, "s1", true)
        );
        assert_eq!(proxy.counters().dropped, 1);
        proxy.clear_rules();

        // Muted: the live event is swallowed, the socket stays.
        proxy.mute(true);
        note(&relay, "three").await;
        assert_eq!(next_text(&mut ws, 500).await, None);
        assert!(proxy.counters().muted >= 1);
        proxy.mute(false);
        let fourth = note(&relay, "four").await;
        assert!(next_text(&mut ws, 2000).await.unwrap().contains(&fourth));

        // Injected, then closed with a code of the stand's choice.
        assert_eq!(
            proxy.inject_to_client(r#"["CLOSED","s1","error: stand"]"#),
            1
        );
        assert_eq!(
            next_text(&mut ws, 2000).await.unwrap(),
            r#"["CLOSED","s1","error: stand"]"#
        );
        assert_eq!(proxy.close_all(1013), 1);
        assert_eq!(next_text(&mut ws, 2000).await.unwrap(), "close 1013");
        assert_eq!(proxy.counters().connections, 1);
    }

    /// A cut drops the connection with no close frame: the device reads an
    /// error or the end of its stream.
    #[tokio::test]
    async fn a_cut_drops_the_connection_without_a_close_frame() {
        let relay = StandRelay::start().await;
        let proxy = Proxy::start(relay.url()).await.unwrap();
        let mut ws = client(&proxy).await;
        ws.send(Message::text(r#"["REQ","s1",{"kinds":[1]}]"#))
            .await
            .unwrap();
        assert!(next_text(&mut ws, 2000)
            .await
            .unwrap()
            .starts_with("[\"EOSE\""));
        assert_eq!(proxy.cut_all(), 1);
        let end = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Close(f))) => return Some(format!("a close frame {f:?}")),
                    Some(Ok(_)) => continue,
                    Some(Err(_)) | None => return None,
                }
            }
        })
        .await
        .expect("the end is seen");
        assert_eq!(end, None);
        assert_eq!(proxy.open_connections(), 0);
    }
}
