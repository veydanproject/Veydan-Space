// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The notes to me after a relay connected anew, through the messenger's
//! real pool and a local relay: the
//! module's round names the wraps it holds, and only what the relay holds
//! beyond them reaches the module, whether the relay reconciles (NIP-77) or
//! refuses every run and is asked by a REQ. No fake of the pool: what a
//! `Sync` hands, and how, is the pool's own.

use super::tests::MemSecrets;
use super::*;
use communities_core::notes::wrap_note;
use messenger_core::traits::RelayStatusSnapshot;
use messenger_core::{Ack, PubKey};
use messenger_transport::{RelayConfig, RelayPool};
use nostr_sdk::local_relay::{LocalRelay, RateLimit};

/// The routes of the channels are the process's: these tests take turns.
static ROUTES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long a wait for what the pool and a local relay are sure to do may
/// take: far past it, the thing never came.
const WAIT: Duration = Duration::from_secs(30);

/// The pool as the module meets it, every `Sync` that went written down
/// (its filter and how many events it named as held).
struct Recorded {
    pool: Arc<RelayPool>,
    syncs: std::sync::Mutex<Vec<(serde_json::Value, usize)>>,
}

#[async_trait::async_trait]
impl Transport for Recorded {
    async fn send(&self, out: Outbound) -> messenger_core::Result<Ack> {
        let asked = match &out {
            Outbound::Sync { filter, local, .. } => Some((filter.0.clone(), local.len())),
            _ => None,
        };
        let ack = self.pool.send(out).await?;
        if let Some(asked) = asked {
            self.syncs.lock().unwrap().push(asked);
        }
        Ok(ack)
    }

    fn events(&self) -> mpsc::Receiver<RawEvent> {
        mpsc::channel(1).1
    }

    async fn status(&self) -> RelayStatusSnapshot {
        self.pool.status().await
    }
}

/// A local relay that takes a burst of notes; `refuse_sync`: one that
/// refuses every Negentropy run of more than nothing, so the pool asks it
/// by a REQ.
async fn relay(refuse_sync: bool) -> (LocalRelay, RelayUrl) {
    let mut last = None;
    for _ in 0..5 {
        let mut b = LocalRelay::builder().rate_limit(RateLimit { max_reqs: 500, notes_per_minute: 100_000 }).queries_per_minute(100_000);
        if refuse_sync {
            b = b.max_negentropy_items(0);
        }
        let relay = b.build();
        match relay.run().await {
            Ok(()) => {
                let url = relay.url().await;
                return (relay, RelayUrl::parse(url.as_str_without_trailing_slash()).unwrap());
            }
            Err(e) => last = Some(e),
        }
    }
    panic!("no local relay: {last:?}");
}

fn home(url: &RelayUrl) -> RelayConfig {
    RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }
}

async fn connected(pool: &RelayPool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
        assert!(tokio::time::Instant::now() < deadline, "the pool never connected");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `n` wraps to `me` that are no note of the channels (the messenger's), as
/// a friend sends them, stored on the relay.
async fn publish(writer: &RelayPool, me: &PubKey, n: usize) -> HashSet<String> {
    let friend = Keys::generate();
    let now = i64::try_from(now_secs()).unwrap();
    let mut ids = HashSet::new();
    for i in 0..n {
        let w = wrap_note(&friend, me, None, &format!("a direct message {i}"), now).unwrap();
        ids.insert(w.id.as_hex().to_string());
        assert!(writer.send(Outbound::PublishOwn { event: w }).await.unwrap().is_delivered());
    }
    ids
}

/// One round of the notes to me on my own relays, as the listener runs it
/// and the loop takes what it brings: the asks of the round, then those the
/// events wanted and the spans of the windows found cut, once what came was
/// read (`note_cut_asks`), until none is left. The ids of every event that
/// reached the module, each time it did.
async fn round(service: &ChannelService, keys: &Keys, net: &Recorded, own: &RelayUrl, events: &mut mpsc::UnboundedReceiver<RawEvent>) -> Vec<String> {
    let mut queue: std::collections::VecDeque<Outbound> = service.catch_up_round(keys, &[own.as_str().to_string()]).await.unwrap().into();
    assert!(!queue.is_empty(), "the round asks for the notes to me");
    let mut came = Vec::new();
    let mut asks = 0;
    while let Some(ask) = queue.pop_front() {
        asks += 1;
        assert!(asks < 500, "the round never ends");
        // A socket made anew may still be coming up: the ask is tried again
        // once it is, as the listener tries a round again.
        let deadline = tokio::time::Instant::now() + WAIT;
        while let Err(e) = net.send(ask.clone()).await {
            assert!(tokio::time::Instant::now() < deadline && e.to_string().contains("no relay connected"), "{e}");
            connected(&net.pool).await;
        }
        // The pool hands what a `Sync` brings before it returns.
        while let Ok(raw) = events.try_recv() {
            came.push(raw.json["id"].as_str().unwrap_or_default().to_string());
            let live = !matches!(raw.source, EventSource::Sync { .. });
            service.on_event(keys, &raw.json, live).await.unwrap();
        }
        queue.extend(service.take_asks());
        queue.extend(service.note_cut_asks(false).await);
    }
    came
}

/// The notes to me paged once by the first round of a run, every one of
/// them; after a relay connected anew, a round brings exactly the wraps the
/// relay took meanwhile, each once, none of those held (the messenger's,
/// set aside), asks nothing twice and ends; the next brings nothing. Over a
/// relay that reconciles, and over one that refuses every run (a REQ of
/// each window, of which the pool drops what was named).
async fn a_reconnect_brings_only_what_came_meanwhile(refuse_sync: bool) {
    let _routes = ROUTES.lock().await;
    let (_relay, url) = relay(refuse_sync).await;
    let keys = Keys::generate();
    let me = PubKey::parse(&keys.public_key().to_hex()).unwrap();
    let writer = RelayPool::new(Some(Keys::generate()));
    writer.set_relays(vec![home(&url)]).await.unwrap();
    connected(&writer).await;
    // More than a page of the catch-up (200) of the messenger's wraps.
    let first = publish(&writer, &me, 250).await;

    // My own relays are the route `OWN_ROUTE`, their events the module's.
    let (tx, mut events) = mpsc::unbounded_channel();
    let of_own = url.clone();
    route_channels(Some(ChannelRoutes { relays: Arc::new(move |id: &str| if id == OWN_ROUTE { vec![of_own.clone()] } else { Vec::new() }), events: tx }));
    let pool = Arc::new(RelayPool::new(Some(keys.clone())));
    pool.set_relays(vec![home(&url)]).await.unwrap();
    connected(&pool).await;
    let net = Arc::new(Recorded { pool: pool.clone(), syncs: Default::default() });
    let db = Db::open_in_memory().await.unwrap();
    let service = ChannelService::new(db, Arc::new(MemSecrets::default()), net.clone(), Arc::new(MediaHosts::new().unwrap()), Arc::new(SystemClock));
    service.set_signer(Some(keys.clone()));

    // The first round of the run holds nothing: it pages every wrap.
    let came = round(&service, &keys, &net, &url, &mut events).await;
    let distinct: HashSet<String> = came.iter().cloned().collect();
    assert_eq!(distinct, first, "the first round brings every wrap to me");

    // The socket made anew (what `watch_relays` hears as a relay connected
    // again: `forget` the notes caught); three wraps came while it was not
    // there, which no live subscription brings (`limit` 0).
    pool.reopen();
    connected(&pool).await;
    let meanwhile = publish(&writer, &me, 3).await;
    service.forget_caught();
    let syncs_before = net.syncs.lock().unwrap().len();
    let came = round(&service, &keys, &net, &url, &mut events).await;
    let mut sorted = came.clone();
    sorted.sort();
    let mut want: Vec<String> = meanwhile.iter().cloned().collect();
    want.sort();
    assert_eq!(sorted, want, "only the wraps that came meanwhile, each once");
    let asked: Vec<(serde_json::Value, usize)> = net.syncs.lock().unwrap()[syncs_before..].to_vec();
    assert!(asked.iter().all(|(_, held)| *held > 0), "every ask names what is held: {asked:?}");
    assert!(asked.iter().all(|(f, held)| f["limit"].as_u64() == Some(u64::try_from(*held + communities_core::transport::NOTES_WINDOW_NEW).unwrap())), "{asked:?}");

    // Far more than a window asks beyond what it names (150 > 100): the
    // window is found cut and its span asked again naming what came, until
    // all came (a run of NIP-77 through nostr-sdk hands at most 100 of what
    // it found, in no order).
    pool.reopen();
    connected(&pool).await;
    let many = publish(&writer, &me, 150).await;
    service.forget_caught();
    let syncs_before = net.syncs.lock().unwrap().len();
    let came = round(&service, &keys, &net, &url, &mut events).await;
    let distinct: HashSet<String> = came.iter().cloned().collect();
    let missing: Vec<&String> = many.difference(&distinct).collect();
    let extra: Vec<&String> = distinct.difference(&many).collect();
    assert!(missing.is_empty() && extra.is_empty(), "every wrap that came meanwhile, none held: {} missing, {} not of them (held before: {})", missing.len(), extra.len(), extra.iter().filter(|e| first.contains(**e) || meanwhile.contains(**e)).count());
    assert_eq!(came.len(), many.len(), "each once");
    let asked: Vec<(serde_json::Value, usize)> = net.syncs.lock().unwrap()[syncs_before..].to_vec();
    assert!(asked.len() > 1, "the cut window asked again: {asked:?}");
    let unique: HashSet<String> = asked.iter().map(|(f, held)| format!("{f} {held}")).collect();
    assert_eq!(unique.len(), asked.len(), "nothing asked twice: {asked:?}");

    // Asked again: nothing comes.
    service.forget_caught();
    let came = round(&service, &keys, &net, &url, &mut events).await;
    assert!(came.is_empty(), "nothing the second time: {came:?}");

    route_channels(None);
    pool.shutdown().await;
    writer.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_brings_only_what_came_meanwhile_from_a_relay_that_reconciles() {
    a_reconnect_brings_only_what_came_meanwhile(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reconnect_brings_only_what_came_meanwhile_from_a_relay_asked_by_a_req() {
    a_reconnect_brings_only_what_came_meanwhile(true).await;
}

