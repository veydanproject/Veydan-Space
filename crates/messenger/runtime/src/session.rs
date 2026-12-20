// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A session = a signer + a live ingress loop + an outbox pump + the
//! opening of the inbox (the list of my relations first, then the
//! subscriptions, then one history catch-up; `crate::relations`) + the
//! publisher of that list + a loop that sends the receipts this device
//! owes + the presence loop (`crate::presence`) + the keeper of my avatar
//! (`crate::avatars`) + the follower of profiles (`crate::meta`) + the
//! keeper of the queue of requests (`crate::moderation`) + the keeper of
//! my post-quantum key record (`crate::pqkeys`). It exists only
//! while the runtime holds signing keys; the runtime restarts it when the
//! signer or the relay pool changes.

use async_trait::async_trait;
use messenger_core::traits::{SystemClock, UiEvent};
use messenger_core::Clock;
use messenger_core::{Ack, Context, Outbound, PubKey, Result, SyncItem, Timestamp, Transport};
use messenger_dm::DmService;
use messenger_groups::GroupService;
use crate::archive::ArchiveBridge;
use messenger_archive::ArchiveScope;
use messenger_ingress::{filters, Dispatcher, EffectSink, Ingress, IngressLoop, KeptSink, Outbox};
use messenger_store::{cursors, events_raw, settings, Store};
use messenger_transport::RelayPool;
use nostr::key::Keys;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub const UI_EVENT_HISTORY_SYNCED: &str = "history.synced";

/// How long the history task waits for a first relay connection.
const HISTORY_WAIT_FOR_RELAY: Duration = Duration::from_secs(60);
/// How long a catch-up of a scope newly listened to waits for its relays
/// to answer the live inbox (its EOSE, at once for a REQ of `limit: 0`),
/// and how long one of them answering counts for all: then it goes
/// anyway, behind that REQ on the same connection.
const LIVE_FIRST_WAIT: Duration = Duration::from_secs(5);
/// How long a call for a catch-up waits before it is run: the relays that
/// came back together are caught up together, after their subscriptions
/// and sign-in went out again.
const RESYNC_SETTLE: Duration = Duration::from_secs(3);
/// The least time between two runs of the catch-ups again: a relay that
/// keeps dropping is not reconciled on every connection.
const RESYNC_MIN_GAP: Duration = Duration::from_secs(10);
/// How long a catch-up no relay answered, or one a relay asked did not
/// answer, waits before it is tried again, by the number of tries in a row
/// that went so.
const RESYNC_BACKOFF: [Duration; 4] =
    [Duration::from_secs(10), Duration::from_secs(20), Duration::from_secs(40), Duration::from_secs(60)];
/// The times in a row a catch-up of a scope that some relays answered and
/// another asked did not is made: the tries before the last leave the
/// cursor and the scope owed, the last is taken as done and moves the
/// cursor as a catch-up only some relays answered does. A relay that is
/// connected and never answers does not keep the loop going for ever; one
/// whose link is dead is closed by the watch of the sockets within half a
/// minute, and its new connection calls a catch-up anew.
pub(crate) const PARTIAL_TRIES: usize = 5;

/// The waits of `resync_loop`.
#[derive(Clone, Copy, Debug)]
struct Pace {
    settle: Duration,
    min_gap: Duration,
    backoff: [Duration; 4],
}

const PACE: Pace = Pace { settle: RESYNC_SETTLE, min_gap: RESYNC_MIN_GAP, backoff: RESYNC_BACKOFF };
const PUMP_INTERVAL: Duration = Duration::from_secs(5);
/// Setting that remembers when this device was last online.
const KEY_LAST_SEEN: &str = "session.last_seen";
const LAST_SEEN_EVERY_SECS: i64 = 30;
/// How often the rows of the outbox nothing needs any more are deleted
/// (`messenger_store::outbox::prune`): after the first pass of a session,
/// then once an hour.
const PRUNE_OUTBOX_EVERY_SECS: i64 = 60 * 60;

/// Effects go to the outbox (with an immediate pump) and to the UI channel.
pub struct RuntimeSink {
    pub pool: Arc<RelayPool>,
    pub outbox: Outbox,
    pub ui: broadcast::Sender<UiEvent>,
}

#[async_trait]
impl EffectSink for RuntimeSink {
    async fn send(&self, out: Outbound) -> Result<Ack> {
        // Persist first so a crash between here and the relay ack cannot
        // lose the request; the pump publishes it in the background.
        self.outbox.enqueue(out).await?;
        self.outbox.kick();
        Ok(Ack { accepted_by: vec![], rejected_by: vec![] })
    }

    fn emit(&self, event: UiEvent) {
        let _ = self.ui.send(event);
    }

    fn notify(&self, notice: messenger_core::Notice) {
        let _ = self.ui.send(UiEvent { name: "notify".into(), payload: serde_json::to_value(notice).unwrap_or_default() });
    }
}

pub struct Session {
    pub keys: Keys,
    pub started_at: Timestamp,
    ingress: IngressLoop,
    pump: JoinHandle<()>,
    /// Reads my list, subscribes, catches the history up (`crate::relations`).
    inbox: JoinHandle<()>,
    /// Publishes my list after a decision (`crate::relations`).
    relations: JoinHandle<()>,
    /// Sends the receipts this device owes (`crate::receipts`).
    receipts: JoinHandle<()>,
    /// Tells my key, watches the contacts, beats (`crate::presence`).
    presence: JoinHandle<()>,
    /// Looks after my avatar (`crate::avatars`).
    avatars: JoinHandle<()>,
    /// Follows the profiles of whom the relays bring (`crate::meta`).
    meta: JoinHandle<()>,
    /// Keeps the queue of requests: its term and its size (`crate::moderation`).
    requests: JoinHandle<()>,
    /// Keeps what the relays of private servers say of my access
    /// («Нет доступа», `crate::private::access`).
    access: JoinHandle<()>,
    /// The archive of the conversation: hears what the ingress keeps,
    /// replays into it while this session runs (`crate::archive`).
    archive: Arc<ArchiveBridge>,
    /// The steps of the ingress loop, which the archive replays through.
    steps: Arc<Ingress>,
    /// Runs the catch-ups again when the pool calls for it (`resync_loop`).
    resync: JoinHandle<()>,
    /// Publishes my key record and tells the state of this device (`crate::pqkeys`).
    pq: JoinHandle<()>,
    /// Follows the form of this device's own keys of presence and focus
    /// (`crate::pqkeys::ownform`).
    form: JoinHandle<()>,
}

impl Session {
    /// Subscribe to the inbox, start the ingress loop, the outbox pump, the
    /// receipt loop, the presence loop and the history catch-up.
    #[allow(clippy::too_many_arguments)]
    pub async fn start(
        store: Store,
        relays: Arc<crate::RelayService>,
        pool: Arc<RelayPool>,
        keys: Keys,
        outbox: Outbox,
        ui: broadcast::Sender<UiEvent>,
        dispatcher: Arc<Dispatcher>,
        dm: DmService,
        groups: GroupService,
        group_driver: crate::groups::GroupsDriver,
        presence: Arc<crate::presence::PresenceDriver>,
        avatars: crate::avatars::Avatars,
        meta: crate::meta::MetaFollow,
        archive: Arc<ArchiveBridge>,
        pq: Arc<crate::pqkeys::PqKeys>,
    ) -> Result<Self> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let started_at = clock.now();
        let me = PubKey::parse(&keys.public_key().to_hex()).expect("valid pubkey");

        // What arrived while we were offline counts as unread; on a fresh
        // database (no previous session) restored history does not.
        if let Ok(Some(last_seen)) = settings::get(&store, KEY_LAST_SEEN).await {
            if let Ok(at) = last_seen.parse::<i64>() {
                dm.set_unread_floor(at);
            }
        }
        let _ = settings::set(&store, KEY_LAST_SEEN, &started_at.secs().to_string()).await;

        let sink: Arc<dyn EffectSink> =
            Arc::new(RuntimeSink { pool: pool.clone(), outbox: outbox.clone(), ui: ui.clone() });
        let ctx = Context { my_pubkey: me.clone(), session_started_at: started_at, clock };
        // Listening before ingress starts, so nothing it emits is missed.
        let meta = tokio::spawn(meta.follow_loop(me.clone(), ui.subscribe()));
        // The archive hears of every event kept, and replays through the
        // same steps while this session runs.
        let kept: Arc<dyn KeptSink> = archive.clone();
        let ingress = IngressLoop::spawn(pool.events(), store.clone(), Some(keys.clone()), pq.slot(), dispatcher, ctx, sink, Some(kept));
        let steps = ingress.ingress();
        archive.attach(steps.clone(), me.clone());

        // The form of this device's own keys, before the presence loop
        // takes it (internal/messenger-wire.md §8 «Ключи при защите»).
        let form_slot = presence.own_form_slot();
        let seen = crate::pqkeys::ownform::at_start(&pq, &form_slot, &me).await;
        let form = tokio::spawn(crate::pqkeys::ownform::form_loop(pq.clone(), form_slot, me.clone(), seen));
        let receipts = tokio::spawn(crate::receipts::receipt_loop(dm.clone(), groups.clone(), outbox.clone(), keys.clone()));
        let presence = tokio::spawn(crate::presence::presence_loop(presence, pool.clone(), keys.clone()));
        let requests = tokio::spawn(crate::moderation::sweep_loop(
            dm.clone(),
            outbox.clone(),
            ui.clone(),
            crate::moderation::SWEEP_WAIT_FOR_HISTORY,
            crate::moderation::SWEEP_EVERY,
        ));
        let pq = tokio::spawn(crate::pqkeys::pq_loop(pq, keys.clone(), steps.clone()));
        let access = tokio::spawn(crate::private::access::denied_loop(pool.access_signals(), store.clone(), ui.clone()));
        let pump = tokio::spawn(pump_loop(store.clone(), pool.clone(), outbox.clone(), dm.clone(), ui.clone()));
        let quiet = pool.clone();
        avatars.session_started();
        let avatars = tokio::spawn(crate::avatars::keeper_loop(avatars, keys.clone(), move || quiet.is_silent()));
        // The list of my relations first, then the inbox and the history;
        // and a decision taken here rings the publisher of the list.
        let owed = Arc::new(tokio::sync::Notify::new());
        let ring = owed.clone();
        dm.set_relations_hook(Some(Arc::new(move || ring.notify_one())));
        let relations = tokio::spawn(crate::relations::publish_loop(dm.clone(), outbox.clone(), keys.clone(), owed));
        // Taken before the inbox opens, so that a call of its first
        // catch-up is seen.
        let whole = Arc::new(WholeCatchUps::default());
        let resync = tokio::spawn(resync_loop(
            store.clone(),
            pool.clone(),
            me.clone(),
            started_at,
            ui.clone(),
            archive.clone(),
            whole.clone(),
            pool.resync_wanted(),
            PACE,
        ));
        let inbox = tokio::spawn(crate::relations::open_inbox(
            store,
            relays,
            pool,
            keys.clone(),
            dm,
            group_driver,
            outbox,
            me,
            started_at,
            ui,
            archive.clone(),
            whole,
        ));
        Ok(Self { keys, started_at, ingress, pump, inbox, relations, receipts, presence, avatars, meta, requests, access, archive, steps, resync, pq, form })
    }

    /// Whether the keeper of the queue of requests is still running.
    #[cfg(test)]
    pub(crate) fn sweeps_requests(&self) -> bool {
        !self.requests.is_finished()
    }

    pub fn stats(&self) -> (u64, u64, u64, u64, u64) {
        self.ingress.stats.snapshot()
    }

    pub fn stop(&self) {
        self.archive.detach(&self.steps);
        self.ingress.abort();
        self.pump.abort();
        self.inbox.abort();
        self.relations.abort();
        self.receipts.abort();
        self.presence.abort();
        self.avatars.abort();
        self.meta.abort();
        self.requests.abort();
        self.access.abort();
        self.resync.abort();
        self.pq.abort();
        self.form.abort();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Retry what is due, then turn publish results into message statuses.
async fn pump_loop(store: Store, pool: Arc<RelayPool>, outbox: Outbox, dm: DmService, ui: broadcast::Sender<UiEvent>) {
    let mut last_seen_at = 0i64;
    let mut pruned_at = 0i64;
    // A group's request goes to the server of the group.
    let routed = crate::scopes::Routed { store: store.clone(), pool };
    loop {
        // Whichever comes first: something was queued, or it is time to
        // retry what failed earlier.
        tokio::select! {
            _ = outbox.kicked() => {}
            _ = tokio::time::sleep(PUMP_INTERVAL) => {}
        }
        let now = SystemClock.now().secs();
        if now - last_seen_at >= LAST_SEEN_EVERY_SECS {
            last_seen_at = now;
            let _ = settings::set(&store, KEY_LAST_SEEN, &now.to_string()).await;
        }
        pump_pass(&outbox, &routed, &dm, &ui).await;
        // After the pass: what it sent has its status written first. A
        // call that stopped at its bound (a device that never pruned) goes
        // on after the next pass, so the pump is never held long.
        if now - pruned_at >= PRUNE_OUTBOX_EVERY_SECS && !prune_outbox(&store, now).await {
            pruned_at = now;
        }
    }
}

/// The rows of the outbox nothing needs any more go (`outbox::prune`): the
/// table, and the reads of it, stay the size of what is on its way. Whether
/// more is left for the next call.
async fn prune_outbox(store: &Store, now: i64) -> bool {
    match messenger_store::outbox::prune(store, now).await {
        Ok(p) => {
            if p.published + p.abandoned > 0 {
                eprintln!("messenger outbox: pruned {} rows sent and {} given up", p.published, p.abandoned);
            }
            p.cut_short()
        }
        Err(e) => {
            eprintln!("messenger outbox: prune failed: {e}");
            false
        }
    }
}

/// One pass of the outbox: what each batch sent or gave up is turned into
/// message statuses after that batch, while the rest of the pass is on its
/// way, not after the whole pass. The statuses are read (a join of the
/// messages with the outbox) once per batch that sent or gave up
/// something, and once after a pass in which none did, as every pass did
/// before: what another path settled is shown by the next pass.
async fn pump_pass(outbox: &Outbox, transport: &dyn messenger_core::Transport, dm: &DmService, ui: &broadcast::Sender<UiEvent>) {
    let synced = std::sync::atomic::AtomicBool::new(false);
    let sync = || async {
        match dm.sync_statuses().await {
            Ok(events) => {
                for ev in events {
                    let _ = ui.send(ev);
                }
            }
            Err(e) => eprintln!("messenger dm: status sync failed: {e}"),
        }
    };
    let pumped = outbox
        .pump_each(transport, |batch| {
            let settled = batch.published + batch.abandoned > 0;
            if settled {
                synced.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let sync = &sync;
            async move {
                if settled {
                    sync().await;
                }
            }
        })
        .await;
    if let Err(e) = pumped {
        eprintln!("messenger outbox: pump failed: {e}");
    }
    if !synced.load(std::sync::atomic::Ordering::Relaxed) {
        sync().await;
    }
}

/// The local side of the DM history reconciliation with `server` (`None`:
/// the home set): the gift wraps since `since` that came from it, and no
/// others, so a server learns of the ids and times of its own wraps alone
/// (internal/messenger-wire.md, «Серверы»). A private server's are those
/// that came by its relay; the home set's are all the rest but those of a
/// relay of a private server — wraps of the home relays, and those a push
/// left (the relay the push named, else none of a server: of the home set,
/// as a push is). A wrap of the same id that came by both sides is listed
/// on the side of the copy kept, the first that came; the other side then
/// sends it once more, and the ingress drops it as seen. A wrap the
/// archive replayed stands here by the row that stands in for it
/// (`messenger_ingress::stub_of_opened`): on the side of its private
/// server (`EventSource::Server`), or the home set's.
pub(crate) async fn dm_local_set(store: &Store, server: Option<&str>, since: i64) -> Vec<SyncItem> {
    use messenger_core::EventSource;
    let private: std::collections::HashSet<String> = crate::scopes::private_servers(store).await.into_iter().collect();
    // The hybrid wraps that wait for the post-quantum secret
    // (`msg_pq_pending`) are held too: a relay is not asked for them again.
    let waiting = messenger_store::pq_pending::items_since_with_source(store, since).await.unwrap_or_default();
    events_raw::items_since_with_source(store, 1059, since)
        .await
        .unwrap_or_default()
        .into_iter()
        .chain(waiting)
        .filter(|(_, _, source)| {
            let of = match source {
                Some(EventSource::Relay { url } | EventSource::Sync { url }) => Some(messenger_store::servers::id_of(url.as_str())),
                Some(EventSource::Server { id }) => Some(id.clone()),
                Some(EventSource::Archive) | None => None,
            };
            match server {
                Some(id) => of.as_deref() == Some(id),
                None => !of.is_some_and(|of| private.contains(&of)),
            }
        })
        .map(|(id, at, _)| SyncItem { id, created_at: Timestamp(at) })
        .collect()
}

/// One history reconciliation per session and server (`None`: the home
/// set): everything addressed to us there since the last completed
/// catch-up of that server (minus the gift-wrap time jitter and the
/// allowance for a late delivery, `filters::LATE_SECS`), or, on a
/// fresh database, since the archive of the conversation reaches (its
/// high-water mark of the scope, minus the same margin; `crate::archive`,
/// plan §4.4 step 3), or from the beginning without an archive. After the
/// list of my relations was read (`crate::relations::open_inbox`), so the
/// history meets it; and, on a fresh database with an archive, after the
/// archive restored its newest months, so the mark is a real one.
///
/// A catch-up no relay answered is not done (audit §4.1): the cursor stays,
/// and the session's `resync_loop` is called to try it again. Nor is one a
/// connected relay was asked and did not answer, for `PARTIAL_TRIES`
/// (`catch_up_once`): the loop is called for it too.
///
/// The live inbox of the scope asks for nothing stored (`filters::dm_inbox`,
/// `limit: 0`), so this catch-up is what brings the wraps a relay held when
/// the inbox opened: it goes once that REQ was answered
/// (`LIVE_FIRST_WAIT`), so that a wrap the relay took in between is either
/// in the relay's store when the catch-up reads it or comes live.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn history_catch_up(
    store: Store,
    pool: Arc<RelayPool>,
    me: PubKey,
    started_at: Timestamp,
    ui: broadcast::Sender<UiEvent>,
    server: Option<String>,
    archive: Arc<ArchiveBridge>,
    whole: Arc<WholeCatchUps>,
) {
    let scope = crate::scopes::of_server(server.as_deref());
    let deadline = tokio::time::Instant::now() + HISTORY_WAIT_FOR_RELAY;
    loop {
        if pool.connected_in(&scope).await > 0 && !pool.is_silent() {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            pool.want_resync("no relay was connected for the catch-up of the start");
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let live = messenger_core::SubId(crate::scopes::sub_id(filters::SUB_DM_LIVE, server.as_deref()));
    let until = tokio::time::Instant::now() + LIVE_FIRST_WAIT;
    while !pool.live_answered(&live, &scope, LIVE_FIRST_WAIT).await && tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    match catch_up_once(&store, &pool, &me, started_at, &ui, server.as_deref(), &archive, &whole, true).await {
        CaughtUp::Done => {}
        CaughtUp::Partial => pool.want_resync("a relay asked did not answer the catch-up of the start"),
        CaughtUp::No => pool.want_resync("no relay answered the catch-up of the start"),
    }
}

/// How a catch-up of the DM history went (`catch_up_once`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaughtUp {
    /// Done: every relay asked answered, or the last of `PARTIAL_TRIES`
    /// in a row that some did not. The cursor moved (`cursor_after`).
    Done,
    /// Some relays answered and a connected one asked did not, and tries
    /// remain: the cursor stays, the scope is owed.
    Partial,
    /// No relay answered: the cursor stays, the scope is owed.
    No,
}

/// The catch-ups of the DM history of a session that every relay of their
/// scope answered: when the last of each began (`asked_at`), by the key of
/// its cursor (`cursors::of_server`). In memory, for the session alone.
///
/// One catch-up at a time (`turn`): the one of the start and one the pool
/// called for may come together, and the rule of the cursor (`cursor_after`)
/// counts on each beginning after the one before it ended.
///
/// And the catch-ups in a row, by the same key, that some relays answered
/// and a connected one asked did not (`partial`): up to `PARTIAL_TRIES`.
/// A catch-up every relay asked answered clears the count of its key, a
/// new call of the pool (`resync_loop`) clears them all.
#[derive(Default)]
pub(crate) struct WholeCatchUps {
    began: std::sync::Mutex<std::collections::HashMap<String, i64>>,
    partial: std::sync::Mutex<std::collections::HashMap<String, usize>>,
    turn: tokio::sync::Mutex<()>,
}

impl WholeCatchUps {
    /// One more partial catch-up of `key`; how many in a row now.
    fn partial_once_more(&self, key: &str) -> usize {
        let mut held = self.partial.lock().unwrap_or_else(|p| p.into_inner());
        let n = held.entry(key.to_string()).or_insert(0);
        *n += 1;
        *n
    }

    fn partial_ended(&self, key: &str) {
        self.partial.lock().unwrap_or_else(|p| p.into_inner()).remove(key);
    }

    fn partial_reset(&self) {
        self.partial.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    fn get(&self, key: &str) -> Option<i64> {
        self.began.lock().unwrap_or_else(|p| p.into_inner()).get(key).copied()
    }

    fn set(&self, key: &str, at: Option<i64>) {
        let mut held = self.began.lock().unwrap_or_else(|p| p.into_inner());
        match at {
            Some(at) => held.insert(key.to_string(), at),
            None => held.remove(key),
        };
    }
}

/// Where the DM cursor of a scope goes after a catch-up a relay answered,
/// and what is remembered for the next one: `(advance to, remembered)`.
///
/// The cursor says from where the next catch-up asks (less the two days of
/// `DM_LIVE_MARGIN_SECS` and the day of `LATE_SECS`); so it must never
/// stand past an event this device does not hold for good. A catch-up hands its events
/// to the ingress's queue and returns before they are stored, so the
/// moment a catch-up began is not safe yet when it ends: a crash then loses
/// what still waits in the queue. The moment the previous catch-up of this
/// session began is safer by a whole run: everything the relays held then
/// was handed over by that catch-up, the ingress takes its queue in order,
/// and since then the session waited for a call (`RESYNC_MIN_GAP` at the
/// least) and this catch-up went through, its own events queued behind
/// those. (Not a proof: an ingress still behind by more than a run, and a
/// crash then, would leave an event older than the cursor less the margins
/// unasked; the margins of three days make that an event that came that
/// late.) Hence the lag of one run: after a catch-up that every relay of
/// the scope answered (`whole`), the cursor goes to when the previous such
/// one began (none yet: to the start of the session, `started_at`, as it
/// always did), and this one's `asked_at` is remembered for the next. A
/// catch-up only some relays answered moves the cursor to `started_at`, as
/// always, and leaves the remembered moment: a relay that did not answer
/// may hold what the others did not. (One a connected relay was asked and
/// did not answer is not taken as done until its last try,
/// `catch_up_once`; one a relay of the scope was not connected for is.)
///
/// The window behind the cursor is what lets a cursor move while events
/// are still on their way: a wrap is dated up to two days before its
/// signing and its sender may deliver it up to `LATE_SECS` after, so a
/// wrap that reached a relay while this device was between two sockets
/// lies inside the next window as long as it came no later than that. The
/// store's `cursors::advance` never moves a cursor back.
fn cursor_after(started_at: i64, asked_at: i64, whole: bool, previous: Option<i64>) -> (i64, Option<i64>) {
    if whole {
        (previous.unwrap_or(started_at), Some(asked_at))
    } else {
        (started_at, previous)
    }
}

/// The DM history of `server` reconciled once, as `history_catch_up` says,
/// from the cursor less the margin of a wrap's date and the allowance for
/// a late delivery (`cursor_after`). How it went (`CaughtUp`):
/// - every relay asked answered: done, the cursor moves (`cursor_after`);
/// - some answered and a connected one asked did not (the pool names it in
///   `rejected_by`): what only that relay holds may be missing, so the
///   cursor stays and the scope is owed, up to `PARTIAL_TRIES` in a row;
///   the last of them is taken as done and moves the cursor as a catch-up
///   only some relays answered does;
/// - none answered: the cursor stays, the scope is owed.
///
/// The catch-up is told to the page (`UI_EVENT_HISTORY_SYNCED`) whenever a
/// relay answered. A failure is told to the page when `tell`; the tries
/// again of `resync_loop` only log it.
#[allow(clippy::too_many_arguments)]
async fn catch_up_once(
    store: &Store,
    pool: &RelayPool,
    me: &PubKey,
    started_at: Timestamp,
    ui: &broadcast::Sender<UiEvent>,
    server: Option<&str>,
    archive: &ArchiveBridge,
    whole: &WholeCatchUps,
    tell: bool,
) -> CaughtUp {
    let _turn = whole.turn.lock().await;
    let scope = crate::scopes::of_server(server);
    let cursor_key = cursors::of_server(server);
    let cursor = cursors::get(store, filters::CURSOR_DM_INBOX, cursor_key).await.ok().flatten();
    let since = match cursor {
        Some(c) => dm_since(c),
        None => {
            archive.wait_restored().await;
            let scope = match server {
                Some(id) => ArchiveScope::DmServer { id: id.to_string() },
                None => ArchiveScope::Dm,
            };
            archive.since_without_cursor(&scope, filters::DM_LIVE_MARGIN_SECS, started_at).await
        }
    };
    // Before the local set is read: what came after it is not in it.
    let asked_at = SystemClock.now().secs();
    let local = dm_local_set(store, server, since).await;
    let result = pool.send(Outbound::Sync { scope: scope.clone(), filter: filters::dm_history(me, Timestamp(since)), local }).await;
    let failure = match result {
        Ok(ack) if !ack.accepted_by.is_empty() => {
            let _ = ui.send(UiEvent { name: UI_EVENT_HISTORY_SYNCED.into(), payload: serde_json::json!({ "since": since }) });
            if ack.rejected_by.is_empty() {
                whole.partial_ended(cursor_key);
            } else {
                let tries = whole.partial_once_more(cursor_key);
                let silent: Vec<&str> = ack.rejected_by.iter().map(|(r, _)| r.as_str()).collect();
                if tries < PARTIAL_TRIES {
                    eprintln!("messenger history: {} did not answer the catch-up (try {tries} of {PARTIAL_TRIES}); asked again, the cursor stays", silent.join(", "));
                    return CaughtUp::Partial;
                }
                eprintln!("messenger history: {} did not answer the catch-up {PARTIAL_TRIES} times in a row; taken as done", silent.join(", "));
                whole.partial_ended(cursor_key);
            }
            let readable = pool.readable_in(&scope).await;
            let all = ack.rejected_by.is_empty() && !readable.is_empty() && readable.iter().all(|r| ack.accepted_by.contains(r));
            // A scope without a cursor (a server put in anew) starts its
            // count afresh: a moment kept of its earlier time is not its own.
            let previous = cursor.and(whole.get(cursor_key));
            let (to, remembered) = cursor_after(started_at.secs(), asked_at, all, previous);
            let _ = cursors::advance(store, filters::CURSOR_DM_INBOX, cursor_key, to).await;
            whole.set(cursor_key, remembered);
            return CaughtUp::Done;
        }
        Ok(_) => "no relay answered".to_string(),
        Err(e) => e.to_string(),
    };
    if tell {
        let _ = ui.send(UiEvent {
            name: "error".into(),
            payload: serde_json::json!({ "family": "history", "error": failure }),
        });
    } else {
        eprintln!("messenger history: the catch-up was not done, tried again later: {failure}");
    }
    CaughtUp::No
}

/// From where a catch-up of the DM history asks, by the cursor of its
/// scope: the margin of a wrap's date (`DM_LIVE_MARGIN_SECS`) and the
/// allowance for a late delivery (`LATE_SECS`) behind it (`cursor_after`).
fn dm_since(cursor: i64) -> i64 {
    (cursor - filters::DM_LIVE_MARGIN_SECS - filters::LATE_SECS).max(0)
}

/// The catch-ups again, for as long as the session runs: whenever the pool
/// calls for one (`RelayPool::resync_wanted`: a relay of the pool connected
/// again, events of a live subscription were dropped on the way to the
/// ingress, a catch-up no relay answered or one a relay did not), the DM
/// history of the home set and of every private server; one no relay
/// answered is tried again after `RESYNC_BACKOFF`, until one does, and one
/// a connected relay asked did not answer likewise, `PARTIAL_TRIES` times
/// in a row at most (`catch_up_once`; a new call counts afresh). Each run
/// tells the others with a catch-up of their own
/// (`RelayPool::tell_resync_due`: the groups, by the beat of the runtime),
/// so they follow the same calls and the same backoff. Negentropy names
/// what is missing, so a run costs little when nothing is.
#[allow(clippy::too_many_arguments)]
async fn resync_loop(
    store: Store,
    pool: Arc<RelayPool>,
    me: PubKey,
    started_at: Timestamp,
    ui: broadcast::Sender<UiEvent>,
    archive: Arc<ArchiveBridge>,
    whole: Arc<WholeCatchUps>,
    mut wanted: tokio::sync::watch::Receiver<u64>,
    pace: Pace,
) {
    let mut owed: std::collections::BTreeSet<Option<String>> = std::collections::BTreeSet::new();
    // The scopes whose last try no relay answered.
    let mut silent: std::collections::BTreeSet<Option<String>> = std::collections::BTreeSet::new();
    let mut unanswered = 0usize;
    let mut last: Option<tokio::time::Instant> = None;
    loop {
        let called = if owed.is_empty() {
            if wanted.changed().await.is_err() {
                return;
            }
            true
        } else {
            let wait = pace.backoff[unanswered.saturating_sub(1).min(pace.backoff.len() - 1)];
            tokio::select! {
                changed = wanted.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    true
                }
                _ = tokio::time::sleep(wait) => false,
            }
        };
        tokio::time::sleep(pace.settle).await;
        if let Some(gap) = last.map(|at| at.elapsed()).filter(|gap| *gap < pace.min_gap) {
            tokio::time::sleep(pace.min_gap - gap).await;
        }
        // The calls that came while this one settled are this run's: each
        // scope again, the tries of a partial answer counted afresh.
        if called || wanted.has_changed().unwrap_or(false) {
            wanted.borrow_and_update();
            whole.partial_reset();
            owed.insert(None);
            owed.extend(crate::scopes::private_servers(&store).await.into_iter().map(Some));
        }
        last = Some(tokio::time::Instant::now());
        if pool.is_silent() {
            continue;
        }
        if called {
            pool.tell_resync_due();
        }
        let mut caught = false;
        for server in owed.clone() {
            let scope = crate::scopes::of_server(server.as_deref());
            if pool.connected_in(&scope).await == 0 {
                continue;
            }
            let was_silent = silent.remove(&server);
            match catch_up_once(&store, &pool, &me, started_at, &ui, server.as_deref(), &archive, &whole, false).await {
                CaughtUp::Done => {
                    owed.remove(&server);
                    caught = true;
                }
                // Owed still, and tried again after the backoff; the others
                // are told once, when it ends a silence, not on each try.
                CaughtUp::Partial => caught |= was_silent,
                CaughtUp::No => {
                    silent.insert(server);
                }
            }
        }
        // A silence ended: what the others asked in it went unanswered too.
        // Not on every try, or a private server that stays down would have
        // the groups asked again every minute.
        if caught && !called {
            pool.tell_resync_due();
        }
        unanswered = if owed.is_empty() { 0 } else { unanswered + 1 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::{EventId, EventSource, RawEvent, RelayUrl};
    use messenger_store::servers;

    async fn wrap_by(store: &Store, n: u64, at: i64, source: EventSource) -> String {
        let id = format!("{n:064x}");
        let raw = RawEvent {
            id: EventId::parse(&id).unwrap(),
            kind: 1059,
            pubkey: PubKey::parse(&"b".repeat(64)).unwrap(),
            created_at: Timestamp(at),
            json: serde_json::json!({ "id": id }),
            source,
        };
        assert!(events_raw::insert_if_new(store, &raw).await.unwrap());
        id
    }

    fn by(url: &str) -> EventSource {
        EventSource::Relay { url: RelayUrl::parse(url).unwrap() }
    }

    fn synced(url: &str) -> EventSource {
        EventSource::Sync { url: RelayUrl::parse(url).unwrap() }
    }

    fn ids(items: &[SyncItem]) -> Vec<String> {
        let mut v: Vec<String> = items.iter().map(|i| i.id.as_hex().to_string()).collect();
        v.sort();
        v
    }

    /// The DM history with a server is reconciled against its own wraps
    /// alone: S1 never hears of the ids of the wraps of the home relays or
    /// of S2, nor the home set of those of S1 and S2; a push's wrap and one
    /// of a relay that is no server's go with the home set.
    #[tokio::test]
    async fn the_local_set_of_a_server_holds_its_own_wraps_alone() {
        let store = Store::open_in_memory().await.unwrap();
        let (home, s1, s2) = ("wss://home.example", "wss://s1.example", "wss://s2.example");
        let row = |url: &str, kind: &str| servers::ServerRow {
            id: String::new(),
            kind: kind.into(),
            name: None,
            relay_url: url.into(),
            relay_key: None,
            media_url: None,
            call_node: None,
            push_mode: servers::PUSH_OFF.into(),
            source: None,
            added_at: 0,
            access: "open".into(),
        };
        servers::put(&store, &row(home, servers::KIND_HOME)).await.unwrap();
        let id1 = servers::put_private(&store, &row(s1, servers::KIND_PRIVATE)).await.unwrap();
        let id2 = servers::put_private(&store, &row(s2, servers::KIND_PRIVATE)).await.unwrap();

        let at_home = wrap_by(&store, 1, 1_000, by(home)).await;
        let history_home = wrap_by(&store, 2, 1_001, synced(home)).await;
        let of_s1 = wrap_by(&store, 3, 1_002, by("wss://S1.example/")).await;
        let history_s1 = wrap_by(&store, 4, 1_003, synced(s1)).await;
        let of_s2 = wrap_by(&store, 5, 1_004, by(s2)).await;
        let pushed = wrap_by(&store, 6, 1_005, synced("wss://push.invalid")).await;
        let elsewhere = wrap_by(&store, 7, 1_006, by("wss://nobody.example")).await;
        let old_home = wrap_by(&store, 8, 10, by(home)).await;

        let mut want_s1 = vec![of_s1, history_s1];
        want_s1.sort();
        assert_eq!(ids(&dm_local_set(&store, Some(&id1), 500).await), want_s1, "S1 hears of its own wraps");
        assert_eq!(ids(&dm_local_set(&store, Some(&id2), 500).await), vec![of_s2]);
        let mut want_home = vec![at_home, history_home, pushed, elsewhere];
        want_home.sort();
        assert_eq!(ids(&dm_local_set(&store, None, 500).await), want_home, "the home set, nothing of S1 or S2");
        assert!(ids(&dm_local_set(&store, None, 0).await).contains(&old_home), "since the cursor");
    }

    #[test]
    fn the_cursor_lags_by_one_whole_catch_up() {
        let start = 1_000;
        // The first whole one: the start of the session, as always, and
        // its own moment remembered.
        assert_eq!(cursor_after(start, 1_100, true, None), (start, Some(1_100)));
        // The next whole one: the moment of the one before.
        assert_eq!(cursor_after(start, 1_200, true, Some(1_100)), (1_100, Some(1_200)));
        // One only some relays answered: the start, and nothing changed.
        assert_eq!(cursor_after(start, 1_300, false, Some(1_200)), (start, Some(1_200)));
        assert_eq!(cursor_after(start, 1_300, false, None), (start, None));
    }

    use messenger_core::Scope;
    use messenger_transport::RelayConfig;
    use nostr_sdk::prelude::{Client, EventBuilder, Kind, Tag};
    use nostr::event::FinalizeEvent;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// What a test waits for at most: far beyond what the thing takes.
    const WAIT: Duration = Duration::from_secs(30);

    /// A way to a relay that can be cut: while `down`, a connection made
    /// to it is closed at once (the ones open are closed by the pool's
    /// `reopen`). What a phone on a bad link has between two sockets.
    async fn cuttable(to: &str) -> (String, Arc<AtomicBool>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = to.trim_start_matches("ws://").trim_end_matches('/').to_string();
        let down = Arc::new(AtomicBool::new(false));
        let is_down = down.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                if is_down.load(Ordering::SeqCst) {
                    drop(client);
                    continue;
                }
                let Ok(server) = tokio::net::TcpStream::connect(&target).await else { continue };
                let (cr, cw) = client.into_split();
                let (sr, sw) = server.into_split();
                for (mut from, mut to) in [(cr, sw), (sr, cw)] {
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 * 1024];
                        while let Ok(n) = from.read(&mut buf).await {
                            if n == 0 || to.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                        let _ = to.shutdown().await;
                    });
                }
            }
        });
        (format!("ws://127.0.0.1:{port}"), down)
    }

    /// A wrap for `me` (kind 1059, or 21059 for a «typing»), of a key of
    /// its own, `ago` seconds in the past as gift wraps are.
    fn wrap_for(me: &Keys, kind: u16, ago: u64) -> nostr_sdk::prelude::Event {
        let at = nostr::types::Timestamp::from_secs(nostr::types::Timestamp::now().as_secs() - ago);
        EventBuilder::new(Kind::from(kind), "sealed")
            .tag(Tag::public_key(me.public_key()))
            .custom_created_at(at)
            .finalize(&Keys::generate())
            .unwrap()
    }

    async fn publish(writer: &Client, ev: &nostr_sdk::prelude::Event) {
        let out = writer.send_event(ev).await.unwrap();
        assert!(!out.success.is_empty(), "the relay took it: {out:?}");
    }

    async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !done().await {
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// «Typing» wraps for `me` sent by `writer` until one comes on
    /// `stream`; what came before it. A relay sends on one connection in
    /// order, so the first marker heard fences everything the connection
    /// carried before it: a check that nothing came is a wait for the
    /// marker, not a quiet while. A «typing» is never stored, so no
    /// catch-up brings one.
    async fn before_a_marker(writer: &Client, me: &Keys, stream: &mut tokio::sync::mpsc::Receiver<messenger_core::RawEvent>) -> Vec<messenger_core::RawEvent> {
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut before = Vec::new();
        loop {
            publish(writer, &wrap_for(me, 21059, 0)).await;
            while let Ok(Some(raw)) = tokio::time::timeout(Duration::from_secs(1), stream.recv()).await {
                if raw.kind == 21059 {
                    return before;
                }
                before.push(raw);
            }
            assert!(tokio::time::Instant::now() < deadline, "no marker came live: {before:?}");
        }
    }

    fn hex_of(ev: &nostr_sdk::prelude::Event) -> String {
        ev.id.to_hex()
    }

    /// The live inbox brings no stored wrap, neither when it opens nor
    /// when its socket is made anew (nostr-sdk sends the REQ again), and
    /// brings every wrap that comes after it, after the new socket too;
    /// the catch-up then brings each wrap the device does not hold, the
    /// one stored while the socket was down among them, once, and nothing
    /// when nothing is missing. The cursor moves by `cursor_after`. Through
    /// the real pool, the real filters, a local relay and a way to it that
    /// is cut.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_live_inbox_asks_nothing_stored_and_the_catch_up_brings_it() {
        let relay = messenger_testkit::local_relay().await;
        let relay_url = relay.url().await.as_str_without_trailing_slash().to_string();
        let (way, down) = cuttable(&relay_url).await;
        let way_url = messenger_core::RelayUrl::parse(&way).unwrap();
        let me = Keys::generate();
        let writer = Client::default();
        writer.add_relay(relay_url.as_str()).await.unwrap();
        writer.connect().and_wait(WAIT).await;
        let stored: Vec<nostr_sdk::prelude::Event> = (0..3).map(|i| wrap_for(&me, 1059, 86_400 + i)).collect();
        for ev in &stored {
            publish(&writer, ev).await;
        }

        let pool = Arc::new(RelayPool::new(Some(me.clone())));
        let mut stream = pool.events();
        pool.set_relays(vec![RelayConfig { url: way_url.clone(), read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        until("connected", async || pool.connected_in(&Scope::Own).await == 1).await;
        let me_pk = PubKey::parse(&me.public_key().to_hex()).unwrap();
        let started_at = Timestamp(SystemClock.now().secs() - 100);
        let since = Timestamp(started_at.secs() - filters::DM_LIVE_MARGIN_SECS);
        let live = Outbound::Subscribe {
            id: messenger_core::SubId(filters::SUB_DM_LIVE.into()),
            filter: filters::dm_inbox(&me_pk, since),
            scope: Scope::Own,
        };
        pool.send(live).await.unwrap();
        assert_eq!(before_a_marker(&writer, &me, &mut stream).await.len(), 0, "nothing stored when the inbox opens");
        let first = wrap_for(&me, 1059, 3_600);
        publish(&writer, &first).await;
        let got = tokio::time::timeout(WAIT, stream.recv()).await.expect("a wrap comes live").unwrap();
        assert_eq!((got.id.as_hex(), &got.source), (hex_of(&first).as_str(), &EventSource::Relay { url: way_url.clone() }));

        // The socket goes; a wrap is stored meanwhile; a new socket.
        down.store(true, Ordering::SeqCst);
        pool.reopen();
        until("the socket closed", async || pool.connected_in(&Scope::Own).await == 0).await;
        let gap = wrap_for(&me, 1059, 7_200);
        publish(&writer, &gap).await;
        down.store(false, Ordering::SeqCst);
        until("connected again", async || pool.connected_in(&Scope::Own).await == 1).await;
        assert_eq!(before_a_marker(&writer, &me, &mut stream).await.len(), 0, "nothing stored when the REQ is sent again");
        let after = wrap_for(&me, 1059, 60);
        publish(&writer, &after).await;
        let got = tokio::time::timeout(WAIT, stream.recv()).await.expect("a wrap comes live on the new socket").unwrap();
        assert_eq!(got.id.as_hex(), hex_of(&after));

        // The device holds what came live, as the ingress would have kept it.
        let store = Store::open_in_memory().await.unwrap();
        for ev in [&first, &after] {
            let raw = RawEvent {
                id: EventId::parse(&hex_of(ev)).unwrap(),
                kind: 1059,
                pubkey: PubKey::parse(&ev.pubkey.to_hex()).unwrap(),
                created_at: Timestamp(ev.created_at.as_secs() as i64),
                json: serde_json::to_value(ev).unwrap(),
                source: EventSource::Relay { url: way_url.clone() },
            };
            assert!(events_raw::insert_if_new(&store, &raw).await.unwrap());
        }
        let ui = broadcast::channel(16).0;
        let archive = ArchiveBridge::new(store.clone(), messenger_giftwrap::PqSlot::default());
        let whole = WholeCatchUps::default();
        let key = cursors::of_server(None);
        assert_eq!(catch_up_once(&store, &pool, &me_pk, started_at, &ui, None, &archive, &whole, false).await, CaughtUp::Done);
        assert_eq!(cursors::get(&store, filters::CURSOR_DM_INBOX, key).await.unwrap(), Some(started_at.secs()), "the first whole one: the start");
        let first_at = whole.get(key).expect("a whole catch-up is remembered");
        assert!(first_at >= started_at.secs());
        // Handed over before the call returned; and what crossed the wire
        // passes `Admit` too (a copy by the relay), fenced by a marker.
        let mut came: Vec<RawEvent> = Vec::new();
        while let Ok(raw) = stream.try_recv() {
            came.push(raw);
        }
        came.extend(before_a_marker(&writer, &me, &mut stream).await);
        let mut missing: Vec<String> = stored.iter().chain([&gap]).map(hex_of).collect();
        missing.sort();
        let mut synced: Vec<String> = came.iter().filter(|r| r.source == (EventSource::Sync { url: way_url.clone() })).map(|r| r.id.as_hex().to_string()).collect();
        synced.sort();
        assert_eq!(synced, missing, "each wrap the device lacks, the one of the gap among them, once");
        for raw in &came {
            assert!(missing.contains(&raw.id.as_hex().to_string()), "nothing the device holds: {raw:?}");
        }
        for id in &missing {
            assert!(came.iter().filter(|r| r.id.as_hex() == id.as_str()).count() <= 2, "over the wire once: {came:?}");
        }

        // Kept, as the ingress would: the next catch-up brings nothing.
        for raw in came.iter().filter(|r| matches!(r.source, EventSource::Sync { .. })) {
            events_raw::insert_if_new(&store, raw).await.unwrap();
        }
        assert_eq!(catch_up_once(&store, &pool, &me_pk, started_at, &ui, None, &archive, &whole, false).await, CaughtUp::Done);
        assert!(stream.try_recv().is_err(), "nothing handed over");
        assert_eq!(before_a_marker(&writer, &me, &mut stream).await.len(), 0, "nothing over the wire");
        assert_eq!(cursors::get(&store, filters::CURSOR_DM_INBOX, key).await.unwrap(), Some(first_at), "the moment of the one before");
        assert!(whole.get(key).unwrap() >= first_at);

        pool.shutdown().await;
        writer.shutdown().await;
    }

    /// A catch-up a relay of the scope did not answer (one that cannot be
    /// reached) moves the cursor to the start of the session, as it always
    /// did, and leaves the moment of the last whole one as it was.
    #[tokio::test]
    async fn a_catch_up_some_relays_answered_moves_the_cursor_to_the_start_alone() {
        let relay = messenger_testkit::local_relay().await;
        let relay_url = messenger_core::RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        // A port nothing listens on: taken and let go.
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let gone_url = messenger_core::RelayUrl::parse(&format!("ws://127.0.0.1:{gone}")).unwrap();
        let me = Keys::generate();
        let pool = RelayPool::new(Some(me.clone()));
        let _stream = pool.events();
        let config = |url: &messenger_core::RelayUrl| RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None };
        pool.set_relays(vec![config(&relay_url), config(&gone_url)]).await.unwrap();
        until("one connected", async || pool.connected_in(&Scope::Own).await == 1).await;
        assert_eq!(pool.readable_in(&Scope::Own).await.len(), 2, "the one out of reach is of the scope");

        let store = Store::open_in_memory().await.unwrap();
        let me_pk = PubKey::parse(&me.public_key().to_hex()).unwrap();
        let ui = broadcast::channel(16).0;
        let archive = ArchiveBridge::new(store.clone(), messenger_giftwrap::PqSlot::default());
        let whole = WholeCatchUps::default();
        let key = cursors::of_server(None);
        let started_at = Timestamp(SystemClock.now().secs() - 100);
        // A scope with a cursor, and a whole catch-up of this session.
        cursors::advance(&store, filters::CURSOR_DM_INBOX, key, started_at.secs() - 500).await.unwrap();
        whole.set(key, Some(started_at.secs() + 50));
        assert_eq!(
            catch_up_once(&store, &pool, &me_pk, started_at, &ui, None, &archive, &whole, false).await,
            CaughtUp::Done,
            "a relay answered, and the other was not asked"
        );
        assert_eq!(cursors::get(&store, filters::CURSOR_DM_INBOX, key).await.unwrap(), Some(started_at.secs()));
        assert_eq!(whole.get(key), Some(started_at.secs() + 50), "the last whole one stays");
        pool.shutdown().await;
    }

    /// A wrap its sender delivered late — dated two days and twelve hours
    /// back, past the margin of a wrap's date behind the cursor — that
    /// reached the relay while this device was between two sockets, after
    /// its cursor had moved past that time less the margin, is brought by
    /// the next catch-up: the window reaches `LATE_SECS` further back.
    /// Through the real pool, the real filters and a local relay.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_wrap_delivered_late_is_brought_by_the_next_catch_up() {
        let relay = messenger_testkit::local_relay().await;
        let relay_url = relay.url().await.as_str_without_trailing_slash().to_string();
        let me = Keys::generate();
        // Delivered while this device had no socket.
        let writer = Client::default();
        writer.add_relay(relay_url.as_str()).await.unwrap();
        writer.connect().and_wait(WAIT).await;
        let late = wrap_for(&me, 1059, 2 * 86_400 + 12 * 3_600);
        publish(&writer, &late).await;

        let pool = RelayPool::new(Some(me.clone()));
        let mut stream = pool.events();
        let url = messenger_core::RelayUrl::parse(&relay_url).unwrap();
        pool.set_relays(vec![RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        until("connected", async || pool.connected_in(&Scope::Own).await == 1).await;
        let store = Store::open_in_memory().await.unwrap();
        let me_pk = PubKey::parse(&me.public_key().to_hex()).unwrap();
        let ui = broadcast::channel(16).0;
        let archive = ArchiveBridge::new(store.clone(), messenger_giftwrap::PqSlot::default());
        let whole = WholeCatchUps::default();
        // The cursor of a session that ran until a moment ago.
        let now = SystemClock.now().secs();
        let key = cursors::of_server(None);
        cursors::advance(&store, filters::CURSOR_DM_INBOX, key, now - 60).await.unwrap();
        assert!((late.created_at.as_secs() as i64) < now - 60 - filters::DM_LIVE_MARGIN_SECS, "past the margin of a wrap's date");
        assert_eq!(catch_up_once(&store, &pool, &me_pk, Timestamp(now - 100), &ui, None, &archive, &whole, false).await, CaughtUp::Done);
        // Handed over before the call returned (and, as any event of a
        // catch-up, its copy by the relay too).
        let mut came = Vec::new();
        while let Ok(raw) = stream.try_recv() {
            came.push((raw.id.as_hex().to_string(), raw.source));
        }
        assert!(came.contains(&(hex_of(&late), EventSource::Sync { url })), "the late wrap, by the catch-up: {came:?}");
        pool.shutdown().await;
        writer.shutdown().await;
    }

    /// A relay that refuses the catch-up of the DM history (kind 1059, not
    /// the live inbox's `limit: 0`) while `refuse` is on, answering every
    /// other request; it counts the requests of the catch-up (a NEG-OPEN,
    /// and the REQ that stands in for a refused one), and holds the one
    /// past `hold_from` while `hold` is on.
    #[derive(Clone, Default)]
    struct Refusing {
        refuse: Arc<AtomicBool>,
        asked: Arc<std::sync::atomic::AtomicUsize>,
        hold: Arc<AtomicBool>,
        hold_from: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl std::fmt::Debug for Refusing {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Refusing")
        }
    }

    impl nostr_sdk::local_relay::QueryPolicy for Refusing {
        fn admit_query<'a>(
            &'a self,
            filter: &'a mut nostr::prelude::Filter,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::QueryPolicyResult> + Send + 'a>> {
            let catch_up = filter.kinds.as_ref().is_some_and(|k| k.contains(&Kind::from(1059u16))) && filter.limit != Some(0);
            let n = if catch_up { self.asked.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 };
            Box::pin(async move {
                while catch_up && self.hold.load(Ordering::SeqCst) && n > self.hold_from.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                if catch_up && self.refuse.load(Ordering::SeqCst) {
                    nostr_sdk::local_relay::QueryPolicyResult::Reject {
                        prefix: nostr_sdk::prelude::MachineReadablePrefix::Error,
                        message: "not now".into(),
                    }
                } else {
                    nostr_sdk::local_relay::QueryPolicyResult::Accept
                }
            })
        }
    }

    impl Refusing {
        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    /// The waits of the loop in a test: short, so that five tries take
    /// moments.
    const QUICK: Pace = Pace { settle: Duration::from_millis(20), min_gap: Duration::from_millis(50), backoff: [Duration::from_millis(100); 4] };

    /// A catch-up that one relay answered and the other, connected, was
    /// asked and did not, is not done: the scope stays owed and the loop
    /// asks again after its pause, the cursor where it was meanwhile; once
    /// the relay answers, the cursor moves. A relay that never answers is
    /// asked `PARTIAL_TRIES` times in a row, the last taken as done (the
    /// cursor moves to the start of the session, as for a catch-up only
    /// some relays answered), and then no more. Through the real pool, the
    /// session's loop and two local relays.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_catch_up_a_relay_did_not_answer_is_asked_again_and_the_cursor_waits() {
        let healthy = messenger_testkit::local_relay().await;
        let policy = Refusing::default();
        let p = policy.clone();
        let silent = messenger_testkit::local_relay_with(move || nostr_sdk::local_relay::LocalRelay::builder().query_policy(p.clone())).await;
        let url_of = async |r: &nostr_sdk::local_relay::LocalRelay| messenger_core::RelayUrl::parse(r.url().await.as_str_without_trailing_slash()).unwrap();
        let (healthy_url, silent_url) = (url_of(&healthy).await, url_of(&silent).await);
        let me = Keys::generate();
        let pool = Arc::new(RelayPool::new(Some(me.clone())));
        let _stream = pool.events();
        let config = |url: &messenger_core::RelayUrl| RelayConfig { url: url.clone(), read: true, write: true, api_key: None, server_id: None };
        pool.set_relays(vec![config(&healthy_url), config(&silent_url)]).await.unwrap();
        until("both connected", async || pool.connected_in(&Scope::Own).await == 2).await;
        let me_pk = PubKey::parse(&me.public_key().to_hex()).unwrap();
        let key = cursors::of_server(None);
        let started_at = Timestamp(SystemClock.now().secs() - 100);
        let before = started_at.secs() - 500;
        let session = async |store: &Store| {
            cursors::advance(store, filters::CURSOR_DM_INBOX, key, before).await.unwrap();
            let archive = Arc::new(ArchiveBridge::new(store.clone(), messenger_giftwrap::PqSlot::default()));
            let wanted = pool.resync_wanted();
            let ui = broadcast::channel(16).0;
            tokio::spawn(resync_loop(store.clone(), pool.clone(), me_pk.clone(), started_at, ui, archive, Arc::new(WholeCatchUps::default()), wanted, QUICK)).abort_handle()
        };
        let cursor = async |store: &Store| cursors::get(store, filters::CURSOR_DM_INBOX, key).await.unwrap();

        // Two tries refused, the third held at the relay: the cursor has
        // not moved. Then the relay answers it, and the cursor moves.
        let store = Store::open_in_memory().await.unwrap();
        let looping = session(&store).await;
        policy.refuse.store(true, Ordering::SeqCst);
        policy.hold_from.store(4, Ordering::SeqCst);
        policy.hold.store(true, Ordering::SeqCst);
        pool.want_resync("a test");
        until("the third try reached the relay", async || policy.asked() > 4).await;
        assert_eq!(cursor(&store).await, Some(before), "two tries a relay did not answer: the cursor stays");
        policy.refuse.store(false, Ordering::SeqCst);
        policy.hold.store(false, Ordering::SeqCst);
        until("the relay answered, and the cursor moved", async || cursor(&store).await == Some(started_at.secs())).await;
        looping.abort();

        // A relay that never answers: five tries, the last taken as done,
        // then no more.
        let store = Store::open_in_memory().await.unwrap();
        let looping = session(&store).await;
        policy.refuse.store(true, Ordering::SeqCst);
        let from = policy.asked();
        pool.want_resync("a test");
        until("taken as done", async || cursor(&store).await == Some(started_at.secs())).await;
        // Each try: the reconciliation refused, and the REQ in its stead.
        assert_eq!(policy.asked() - from, 2 * PARTIAL_TRIES, "asked {PARTIAL_TRIES} times");
        let more = tokio::time::timeout(Duration::from_secs(2), until("asked again", async || policy.asked() > from + 2 * PARTIAL_TRIES)).await;
        assert!(more.is_err(), "no more tries after the last: {}", policy.asked() - from);
        looping.abort();
        pool.shutdown().await;
    }

    /// A relay that answers when the test lets it: each send is told as
    /// it starts (the id of its event) and waits for a permit.
    struct Gated {
        started: tokio::sync::mpsc::UnboundedSender<String>,
        sent: std::sync::Mutex<Vec<String>>,
        open: tokio::sync::Semaphore,
    }

    #[async_trait]
    impl Transport for Gated {
        async fn send(&self, out: Outbound) -> Result<Ack> {
            let Outbound::PublishOwn { event } = out else { panic!("{out:?}") };
            let id = event.id.as_hex().to_string();
            self.sent.lock().unwrap().push(id.clone());
            let _ = self.started.send(id);
            self.open.acquire().await.unwrap().forget();
            Ok(Ack { accepted_by: vec![RelayUrl::parse("wss://ok.example").unwrap()], rejected_by: vec![] })
        }
        fn events(&self) -> tokio::sync::mpsc::Receiver<RawEvent> {
            tokio::sync::mpsc::channel(1).1
        }
        async fn status(&self) -> messenger_core::traits::RelayStatusSnapshot {
            messenger_core::traits::RelayStatusSnapshot::default()
        }
    }

    /// A pass on a slow relay shows what each batch sent as sent before
    /// the next batch goes, not after the whole pass: twenty messages, the
    /// first eight are «sent» in the store and told to the page while the
    /// second batch is still on its way, the rest after.
    #[tokio::test]
    async fn a_pass_shows_each_batch_sent_before_the_next_goes() {
        use messenger_contacts::{ContactService, ProfileService};
        use messenger_store::messages::{self, NewMessage};
        let store = Store::open_in_memory().await.unwrap();
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let dm = DmService::new(store.clone(), contacts, profiles, Arc::new(SystemClock));
        let outbox = Outbox::new(store.clone(), Arc::new(SystemClock));
        for n in 1..=20u64 {
            let event = messenger_core::outbound::WireEvent { id: EventId::parse(&format!("{n:064x}")).unwrap(), json: serde_json::json!({}) };
            let local = outbox.enqueue_message(Outbound::PublishOwn { event }).await.unwrap();
            let m = NewMessage {
                id: format!("m{n}"),
                chat_id: "c".into(),
                wire_id: None,
                direction: messages::DIR_OUT.into(),
                status: messages::STATUS_QUEUED.into(),
                content_type: messages::CT_TEXT.into(),
                text: Some(n.to_string()),
                envelope_json: "{}".into(),
                sender_pubkey: "s".into(),
                reply_to_id: None,
                target_id: None,
                created_at: n as i64,
                is_hidden: false,
                outbox_local_id: Some(local),
                media_json: None,
            };
            messages::insert(&store, &m).await.unwrap();
        }
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(Gated { started, sent: Default::default(), open: tokio::sync::Semaphore::new(0) });
        let ui = broadcast::channel(64).0;
        let mut page = ui.subscribe();
        let pass = tokio::spawn({
            let (outbox, gate, dm, ui) = (outbox.clone(), gate.clone(), dm.clone(), ui.clone());
            async move { pump_pass(&outbox, &*gate, &dm, &ui).await }
        });
        let status = async |n: u64| messages::get(&store, &format!("m{n}")).await.unwrap().unwrap().status;
        for _ in 0..8 {
            tokio::time::timeout(WAIT, starts.recv()).await.expect("a send of the first batch").unwrap();
        }
        assert!(page.try_recv().is_err(), "nothing told while the first batch waits");
        gate.open.add_permits(8);
        // The second batch starts: by then the first one is shown sent.
        tokio::time::timeout(WAIT, starts.recv()).await.expect("a send of the second batch").unwrap();
        let mut told = Vec::new();
        while let Ok(ev) = page.try_recv() {
            told.push(ev.payload["message_id"].as_str().unwrap().to_string());
        }
        told.sort();
        let mut first: Vec<String> = (1..=8).map(|n| format!("m{n}")).collect();
        first.sort();
        assert_eq!(told, first, "the first batch told before the second went");
        assert_eq!(status(8).await, messages::STATUS_SENT);
        assert_eq!(status(9).await, messages::STATUS_QUEUED, "the second batch is still on its way");
        assert!(gate.sent.lock().unwrap().len() <= 16, "the last batch has not gone");
        gate.open.add_permits(100);
        tokio::time::timeout(WAIT, pass).await.expect("the pass ends").unwrap();
        for n in 1..=20 {
            assert_eq!(status(n).await, messages::STATUS_SENT, "m{n}");
        }
    }

    /// The link comes back: a row that failed for want of a link leaves at
    /// once, though its backoff had an hour to run; one a relay refused
    /// waits its backoff. Through the runtime, its session's pump, the
    /// real pool and a local relay behind a door that is shut and opened.
    #[tokio::test]
    async fn the_link_back_sends_at_once_what_failed_for_want_of_it() {
        use nostr::prelude::ToBech32;
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let door = crate::testing::Door::to(&url).await;
        let dir = tempfile::tempdir().unwrap();
        let rt = crate::MessengerRuntime::start(
            crate::MessengerConfig::new(dir.path().join("messenger")),
            Arc::new(messenger_testkit::MemorySecretStore::unlocked()),
        )
        .await
        .unwrap();
        rt.relays().add_user(&door.url, None).await.unwrap();
        rt.servers_use_own().await.unwrap();
        let keys = Keys::generate();
        rt.identity().import_nsec(&keys.secret_key().to_bech32().unwrap()).await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        let pool = rt.relays().pool().await;
        until("the relay is reached", async || pool.connected_in(&Scope::Own).await == 1).await;
        let beat = Duration::from_millis(100);
        rt.net_beat(beat, Duration::ZERO).await;

        // The link falls, and is seen down.
        door.set_open(false);
        door.cut();
        until("the link fell", async || pool.connected_in(&Scope::Own).await == 0).await;
        rt.net_beat(beat, Duration::ZERO).await;
        let note = |text: &str| {
            let ev = EventBuilder::new(Kind::from(1u16), text).finalize(&keys).unwrap();
            messenger_core::outbound::WireEvent { id: EventId::parse(&ev.id.to_hex()).unwrap(), json: serde_json::to_value(&ev).unwrap() }
        };
        let offline = rt.outbox().enqueue(Outbound::PublishOwn { event: note("offline") }).await.unwrap();
        let refused = rt.outbox().enqueue(Outbound::PublishOwn { event: note("refused") }).await.unwrap();
        rt.outbox().kick();
        let row = async |id: &str| messenger_store::outbox::get(rt.store(), id).await.unwrap().unwrap();
        until("both failed for want of a link", async || row(&offline).await.state == "failed" && row(&refused).await.state == "failed").await;
        assert!(!row(&offline).await.last_error.unwrap().starts_with(messenger_store::outbox::REFUSED_PREFIX));
        // Both with an hour of backoff before them; the second refused by
        // a relay on its last try.
        let later = SystemClock.now().secs() + 3_600;
        sqlx::query("UPDATE msg_outbox SET next_retry_at = ? WHERE local_id = ?").bind(later).bind(&offline).execute(rt.store().pool()).await.unwrap();
        let why = format!("{}{url}: blocked: not here", messenger_store::outbox::REFUSED_PREFIX);
        messenger_store::outbox::mark_failed(rt.store(), &refused, &why, later, true).await.unwrap();

        // The link comes back.
        door.set_open(true);
        until("connected again", async || pool.connected_in(&Scope::Own).await == 1).await;
        rt.net_beat(beat, Duration::ZERO).await;
        until("what failed for want of a link left", async || row(&offline).await.state == "published").await;
        let r = row(&refused).await;
        assert_eq!((r.state.as_str(), r.next_retry_at), ("failed", later), "a refusal waits its backoff");
        drop(pool);
        rt.shutdown().await;
    }
}
