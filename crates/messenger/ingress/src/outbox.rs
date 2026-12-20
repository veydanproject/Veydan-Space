// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Persistent outbox. `enqueue` stores an `Outbound` and returns a local id;
//! `pump` sends everything that is due and records the outcome. A relay
//! that accepted counts as published; anything else is retried with
//! backoff 5 / 15 / 30 / 60 / 120 s. The stored request holds the signed
//! event, so every retry republishes the same event id — but for a gift
//! wrap of a message sealed under NIP-44 to a receiver whose post-quantum
//! key this device holds by now: that one is sealed anew before it leaves,
//! hybrid, for the same rumor, and takes the place of the old one in the
//! row ([`Reseal`]; internal/messenger-wire.md §0, «Очередь и новый
//! ключ»).
//!
//! A message the user wrote (`enqueue_message`) is tried for an hour, then
//! given up; a relay that refuses it outright gives it up sooner. A network
//! that is down is no refusal: it only runs the hour out. A receipt
//! (`enqueue_for`) is given up the same way after a time of its own.
//! A relay that holds a newer event of the same address, or the author's
//! deletion of it, settles any row at once, as an acceptance does.
//! Everything else (`enqueue`) is tried until it leaves.

use messenger_core::{Ack, Clock, Outbound, Result, Scope, Transport};
use messenger_store::{banned, outbox as repo, Store};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

/// Why an item for a group the network closes was given up: the word of
/// `messenger_groups::service::ERR_GROUP_BANNED`, spelled here again since
/// this crate does not depend on the groups.
pub const GROUP_BANNED: &str = "group_banned";
const BACKOFF_SECS: [i64; 5] = [5, 15, 30, 60, 120];
/// A `publishing` row older than this is considered abandoned (crash mid-send).
const STALE_PUBLISHING_SECS: i64 = 60;
/// How many outbox items are published at the same time.
const PUMP_CONCURRENCY: usize = 8;
/// How long a message the user wrote is tried.
pub const MESSAGE_TTL_SECS: i64 = 60 * 60;
/// Outright refusals by relays after which a message is given up.
pub const REFUSALS_BEFORE_FAILED: i64 = 3;
/// The answers of NIP-01 that mean "no, and asking again will not help".
/// Rate limits, auth and anything unknown are not among them.
const REFUSALS: [&str; 5] = ["blocked:", "invalid:", "restricted:", "pow:", "mute:"];
/// The answers that say there is nothing left to send: the relay holds a
/// newer event of the same address (`replaced:`), or a deletion by its
/// author came first (`deleted:`). Asking again gets the same word, and the
/// event is no failure of the user's: the row is done, as if accepted.
const SETTLED: [&str; 2] = ["replaced:", "deleted:"];

pub fn retry_delay(attempts: i64) -> i64 {
    let i = attempts.clamp(0, BACKOFF_SECS.len() as i64 - 1) as usize;
    BACKOFF_SECS[i]
}

#[derive(Clone)]
pub struct Outbox {
    store: Store,
    clock: Arc<dyn Clock>,
    /// Wakes the background pump when something was queued.
    kick: Arc<tokio::sync::Notify>,
    /// Nothing is given up for its deadline before this time: the app was
    /// off or the device slept, and the relays are only coming back.
    hold_until: Arc<AtomicI64>,
    /// What looks at a request before each try and may put another in its
    /// place ([`Self::set_reseal`]). One for every clone of the outbox.
    reseal: Arc<std::sync::RwLock<Option<Arc<dyn Reseal>>>>,
}

/// What may put another request in the place of a queued one before it
/// leaves: the runtime's, which seals anew, hybrid, a gift wrap of a
/// message sealed under NIP-44 to a receiver whose post-quantum key this
/// device holds by now (`messenger_dm::DmService::reseal_queued`). The
/// queue itself holds signed events and knows nothing of keys.
#[async_trait::async_trait]
pub trait Reseal: Send + Sync {
    /// `Some`: what leaves in the place of `out`, the request of the row
    /// `local_id`; the row keeps it from then on, its state, tries and
    /// deadline as they were. `None`: the row leaves as it is. An error:
    /// neither leaves this time, and the row is tried again as after a
    /// network that was down, within its deadline.
    async fn reseal(&self, local_id: &str, out: &Outbound) -> Result<Option<Outbound>>;
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PumpReport {
    pub published: usize,
    pub failed: usize,
    /// Given up: past the deadline, or refused.
    pub abandoned: usize,
}

/// What one try came to.
enum Outcome {
    Published,
    /// A relay said no, but what the event stood for is there already, or
    /// moot ([`SETTLED`]): done, without a word to the user.
    Settled,
    /// A relay said no; asking again will not help.
    Refused(String),
    /// No relay was reached, or none answered: the network.
    Unreached(String),
}

impl Outbox {
    pub fn new(store: Store, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            clock,
            kick: Arc::new(tokio::sync::Notify::new()),
            hold_until: Arc::new(AtomicI64::new(0)),
            reseal: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Every request is shown to `reseal` before each try from now on, by
    /// this outbox and all its clones ([`Reseal`]).
    pub fn set_reseal(&self, reseal: Arc<dyn Reseal>) {
        *self.reseal.write().unwrap() = Some(reseal);
    }

    /// Ask the background pump to run now. Callers do not wait for relays:
    /// what they queued is already stored.
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    /// Resolves when `kick` was called (at once if it already was).
    pub async fn kicked(&self) {
        self.kick.notified().await;
    }

    /// Nothing is given up for its deadline before `until`: called when the
    /// session starts and when the device wakes, so that messages that ran
    /// out meanwhile get a try once the relays are back.
    pub fn hold_expiry(&self, until: i64) {
        self.hold_until.fetch_max(until, Ordering::Relaxed);
    }

    /// Persist and return the local id. Tried until it leaves.
    pub async fn enqueue(&self, out: Outbound) -> Result<String> {
        self.put(out, None).await
    }

    /// A message the user wrote: tried for `MESSAGE_TTL_SECS`, then given up.
    pub async fn enqueue_message(&self, out: Outbound) -> Result<String> {
        self.put(out, Some(MESSAGE_TTL_SECS)).await
    }

    /// Tried for `ttl_secs`, then given up, as a message is: for what is
    /// worth nothing once late (a receipt).
    pub async fn enqueue_for(&self, out: Outbound, ttl_secs: i64) -> Result<String> {
        self.put(out, Some(ttl_secs)).await
    }

    /// Several at once, tried until they leave, in the order given: all
    /// of them are stored or none is. For what is one thing in several
    /// events (the pages of key envelopes of a group operation, then the
    /// operation): a crash never leaves a part of it queued, and after a
    /// restart the rest goes out as the very events that were stored.
    pub async fn enqueue_all(&self, outs: Vec<Outbound>) -> Result<Vec<String>> {
        let now = self.clock.now().secs();
        let ids: Vec<String> = outs.iter().map(|_| new_local_id()).collect();
        let rows: Vec<(String, &Outbound)> = ids.iter().cloned().zip(outs.iter()).collect();
        repo::enqueue_all(&self.store, &rows, now, None).await?;
        Ok(ids)
    }

    async fn put(&self, out: Outbound, ttl: Option<i64>) -> Result<String> {
        let local_id = new_local_id();
        let now = self.clock.now().secs();
        repo::enqueue(&self.store, &local_id, &out, now, ttl.map(|t| now + t)).await?;
        Ok(local_id)
    }

    /// Send everything due. Never fails on a single item; the report says
    /// how many went through.
    ///
    /// Items go out concurrently (a message, its self-copy and a control
    /// signal do not wait for each other), a few at a time.
    pub async fn pump(&self, transport: &dyn Transport) -> Result<PumpReport> {
        self.pump_each(transport, |_| async {}).await
    }

    /// [`Self::pump`], with `after` called after each batch with what that
    /// batch came to, before the next batch goes: what a batch sent is
    /// shown as sent while the rest of the pass is still on its way.
    ///
    /// The rows due are read again before each batch, and the batch is the
    /// first [`PUMP_CONCURRENCY`] of them not tried in this pass: rows never
    /// tried (fresh, or retried by the user) first, then those tried
    /// before, each in the order of [`repo::due`] (oldest first, what was
    /// queued together in its order). So a row queued while a pass runs leaves in the batch
    /// right after the one under way, behind only the rows never tried
    /// that were queued before it, not behind the retries of the pass. A
    /// row is tried once in a pass. The pass ends when no row it has not
    /// tried is due.
    pub async fn pump_each<F, Fut>(&self, transport: &dyn Transport, mut after: F) -> Result<PumpReport>
    where
        F: FnMut(PumpReport) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let mut report = PumpReport::default();
        let mut tried: std::collections::HashSet<String> = std::collections::HashSet::new();
        loop {
            let now = self.clock.now().secs();
            let mut due = repo::due(&self.store, now, STALE_PUBLISHING_SECS).await?;
            // Stable: each kind keeps the order of the queue.
            due.sort_by_key(|row| row.attempts > 0);
            let batch: Vec<repo::OutboxRow> = due
                .into_iter()
                .filter(|row| !tried.contains(&row.local_id))
                .take(PUMP_CONCURRENCY)
                .collect();
            if batch.is_empty() {
                break;
            }
            tried.extend(batch.iter().map(|row| row.local_id.clone()));
            let results = futures_util::future::join_all(batch.iter().map(|row| self.pump_one(transport, row, now))).await;
            let mut of_batch = PumpReport::default();
            for r in results {
                match r? {
                    Some(true) => of_batch.published += 1,
                    Some(false) => of_batch.abandoned += 1,
                    None => of_batch.failed += 1,
                }
            }
            report.published += of_batch.published;
            report.abandoned += of_batch.abandoned;
            report.failed += of_batch.failed;
            after(of_batch).await;
        }
        Ok(report)
    }

    /// The link came back: every row whose last try reached no relay that
    /// refused it (no relay connected, none answered in time) is due now
    /// rather than after its backoff; one a relay refused keeps its
    /// backoff ([`repo::due_now_unrefused`]). How many.
    pub async fn link_back(&self) -> Result<u64> {
        repo::due_now_unrefused(&self.store, self.clock.now().secs()).await
    }

    /// `Some(true)` published, `Some(false)` given up, `None` failed and
    /// rescheduled.
    async fn pump_one(&self, transport: &dyn Transport, row: &repo::OutboxRow, now: i64) -> Result<Option<bool>> {
        let out = match row.outbound() {
            Ok(o) => o,
            Err(e) => {
                repo::mark_abandoned(&self.store, &row.local_id, &format!("corrupt: {e}")).await?;
                return Ok(Some(false));
            }
        };
        // What was queued for a group before the network closed it never
        // leaves: given up with the word the commands refuse with, so that
        // a message of it reads as failed rather than waiting forever.
        if let Outbound::PublishScoped { scope: Scope::Group { id }, .. } = &out {
            if banned::group_contains(&self.store, id).await? {
                repo::mark_abandoned(&self.store, &row.local_id, GROUP_BANNED).await?;
                return Ok(Some(false));
            }
        }
        repo::mark_publishing(&self.store, &row.local_id).await?;
        let outcome = match self.resealed(&row.local_id, out).await {
            Ok(out) => match transport.send(out).await {
                Ok(ack) if ack.is_delivered() || is_non_publish(row) => Outcome::Published,
                Ok(ack) => verdict(&ack),
                Err(e) => Outcome::Unreached(e.to_string()),
            },
            // Neither sealed anew nor sent as it was: a wrap that would go
            // under NIP-44 to a key held is not sent, and is tried again.
            Err(e) => Outcome::Unreached(format!("not sealed anew: {e}")),
        };
        // The deadline is looked at after a try: one past it gets its last.
        let expired = row.expires_at.is_some_and(|at| now >= at.max(self.hold_until.load(Ordering::Relaxed)));
        let (why, refused) = match outcome {
            Outcome::Published | Outcome::Settled => {
                repo::mark_published(&self.store, &row.local_id).await?;
                return Ok(Some(true));
            }
            Outcome::Refused(why) => (why, true),
            Outcome::Unreached(why) => (why, false),
        };
        if row.expires_at.is_some() {
            let given_up = if refused && row.rejections + 1 >= REFUSALS_BEFORE_FAILED {
                Some(why.clone())
            } else if expired {
                Some(format!("expired: {why}"))
            } else {
                None
            };
            if let Some(reason) = given_up {
                repo::mark_abandoned(&self.store, &row.local_id, &reason).await?;
                return Ok(Some(false));
            }
        }
        // Backoff grows with the tries so far: the 1st failure waits 5 s.
        let next = now + retry_delay(row.attempts);
        repo::mark_failed(&self.store, &row.local_id, &why, next, refused).await?;
        Ok(None)
    }

    /// `out`, or what [`Reseal`] puts in its place, stored in the row
    /// first: a later try, after a restart too, sends what was stored, and
    /// the hook finds nothing more to do with it.
    async fn resealed(&self, local_id: &str, out: Outbound) -> Result<Outbound> {
        let hook = self.reseal.read().unwrap().clone();
        let Some(hook) = hook else { return Ok(out) };
        match hook.reseal(local_id, &out).await? {
            None => Ok(out),
            Some(new) => {
                repo::replace(&self.store, local_id, &new).await?;
                Ok(new)
            }
        }
    }

    /// The user asked: due now, counters reset, a message gets a fresh hour.
    /// What it sends is shown to [`Reseal`] at the try, as at every try.
    pub async fn retry_now(&self, local_id: &str) -> Result<()> {
        repo::retry_now(&self.store, local_id, self.clock.now().secs(), MESSAGE_TTL_SECS).await
    }

    pub async fn pending(&self) -> Result<i64> {
        repo::count_pending(&self.store).await
    }
}

/// What the relays' answers say when none accepted.
fn verdict(ack: &Ack) -> Outcome {
    if ack.rejected_by.iter().any(|(_, why)| is_settled(why)) {
        return Outcome::Settled;
    }
    match ack.rejected_by.iter().find(|(_, why)| is_refusal(why)) {
        Some((url, why)) => Outcome::Refused(format!("{}{}: {why}", repo::REFUSED_PREFIX, url.as_str())),
        None => Outcome::Unreached(format!("no relay accepted ({} failed)", ack.rejected_by.len())),
    }
}

fn is_refusal(why: &str) -> bool {
    let why = why.to_ascii_lowercase();
    REFUSALS.iter().any(|p| why.contains(p))
}

fn is_settled(why: &str) -> bool {
    let why = why.to_ascii_lowercase();
    SETTLED.iter().any(|p| why.contains(p))
}

/// Subscribe/unsubscribe/sync requests have no relay acks; the transport
/// returning `Ok` is success.
fn is_non_publish(row: &repo::OutboxRow) -> bool {
    !row.outbound_json.contains("\"op\":\"publish_")
}

fn new_local_id() -> String {
    use std::sync::atomic::AtomicU64;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{t:x}-{n:x}-{:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use messenger_core::outbound::WireEvent;
    use messenger_core::traits::{RelayStatusSnapshot, SystemClock};
    use messenger_core::{EventId, MessengerError, RawEvent, RelayUrl};
    use std::sync::Mutex;
    use tokio::sync::mpsc;

    /// Transport whose answer is scripted per call; the last answer repeats.
    struct Scripted {
        answers: Mutex<Vec<Result<Ack>>>,
        calls: Mutex<usize>,
    }

    impl Scripted {
        fn new(answers: Vec<Result<Ack>>) -> Self {
            Self { answers: Mutex::new(answers), calls: Mutex::new(0) }
        }
    }

    #[async_trait]
    impl Transport for Scripted {
        async fn send(&self, _out: Outbound) -> Result<Ack> {
            *self.calls.lock().unwrap() += 1;
            let mut answers = self.answers.lock().unwrap();
            if answers.len() > 1 {
                answers.remove(0)
            } else {
                match &answers[0] {
                    Ok(a) => Ok(a.clone()),
                    Err(e) => Err(MessengerError::Transport(e.to_string())),
                }
            }
        }
        fn events(&self) -> mpsc::Receiver<RawEvent> {
            mpsc::channel(1).1
        }
        async fn status(&self) -> RelayStatusSnapshot {
            RelayStatusSnapshot::default()
        }
    }

    struct FixedClock(Mutex<i64>);
    impl Clock for FixedClock {
        fn now(&self) -> messenger_core::Timestamp {
            messenger_core::Timestamp(*self.0.lock().unwrap())
        }
    }

    fn setup() -> (Arc<FixedClock>, impl std::future::Future<Output = (Store, Outbox)>) {
        let clock = Arc::new(FixedClock(Mutex::new(1_000)));
        let c = clock.clone();
        (clock, async move {
            let store = Store::open_in_memory().await.unwrap();
            let outbox = Outbox::new(store.clone(), c);
            (store, outbox)
        })
    }

    fn publish() -> Outbound {
        Outbound::PublishOwn {
            event: WireEvent { id: EventId::parse(&"a".repeat(64)).unwrap(), json: serde_json::json!({}) },
        }
    }

    fn accepted() -> Result<Ack> {
        Ok(Ack { accepted_by: vec![RelayUrl::parse("wss://ok.example").unwrap()], rejected_by: vec![] })
    }

    fn answered(why: &str) -> Result<Ack> {
        Ok(Ack { accepted_by: vec![], rejected_by: vec![(RelayUrl::parse("wss://no.example").unwrap(), why.into())] })
    }

    fn offline() -> Result<Ack> {
        Err(MessengerError::Transport("no relay connected".into()))
    }

    async fn row(store: &Store, id: &str) -> repo::OutboxRow {
        repo::get(store, id).await.unwrap().unwrap()
    }

    /// Pumps at every second from `from` to `to`, as long as it takes.
    async fn pump_until(outbox: &Outbox, t: &Scripted, clock: &FixedClock, to: i64) {
        loop {
            outbox.pump(t).await.unwrap();
            let now = *clock.0.lock().unwrap();
            if now >= to {
                break;
            }
            *clock.0.lock().unwrap() = (now + 5).min(to);
        }
    }

    #[test]
    fn backoff_table() {
        assert_eq!(retry_delay(0), 5);
        assert_eq!(retry_delay(1), 15);
        assert_eq!(retry_delay(4), 120);
        assert_eq!(retry_delay(99), 120);
    }

    #[test]
    fn refusals_are_told_from_the_network() {
        for why in ["blocked: spam", "rejected by wss://x: invalid: bad signature", "restricted: not allowed", "pow: difficulty 20"] {
            assert!(is_refusal(why), "{why}");
        }
        for why in ["rate-limited: slow down", "auth-required: who are you", "timeout", "not connected", "premature exit", ""] {
            assert!(!is_refusal(why), "{why}");
        }
    }

    #[test]
    fn a_newer_event_or_a_deletion_settles_the_row() {
        for why in ["replaced: have newer event", "deleted: user requested deletion", "rejected by wss://x: Replaced: have newer event"] {
            assert!(is_settled(why), "{why}");
            assert!(!is_refusal(why), "{why}");
        }
        for why in ["duplicate: have this event", "invalid: older than this relay keeps", "rate-limited: slow down", ""] {
            assert!(!is_settled(why), "{why}");
        }
    }

    /// `replaced:` and `deleted:` are final, and no failure: the row is
    /// done at the first answer, a message among them, and never tried again.
    #[tokio::test]
    async fn a_replaced_or_deleted_answer_is_done_at_once() {
        for why in ["replaced: have newer event", "deleted: user requested deletion"] {
            let (clock, made) = setup();
            let (store, outbox) = made.await;
            let message = outbox.enqueue_message(publish()).await.unwrap();
            let other = outbox.enqueue(publish()).await.unwrap();
            let t = Scripted::new(vec![answered(why)]);
            let report = outbox.pump(&t).await.unwrap();
            assert_eq!(report, PumpReport { published: 2, ..Default::default() }, "{why}");
            for id in [&message, &other] {
                let r = row(&store, id).await;
                assert_eq!((r.state.as_str(), r.rejections), ("published", 0), "{why}");
            }
            assert_eq!(outbox.pending().await.unwrap(), 0);
            *clock.0.lock().unwrap() += MESSAGE_TTL_SECS;
            outbox.pump(&t).await.unwrap();
            assert_eq!(*t.calls.lock().unwrap(), 2, "{why}: not sent again");
        }
    }

    /// The relay's word for an event past its term of keeping (an outbox
    /// that waited days offline) is final: a message is given up as refused.
    #[tokio::test]
    async fn an_event_older_than_the_relay_keeps_is_a_refusal() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![answered("invalid: older than this relay keeps")]);
        for _ in 0..REFUSALS_BEFORE_FAILED - 1 {
            assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
            *clock.0.lock().unwrap() += 200;
        }
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
        assert_eq!(row(&store, &id).await.state, repo::STATE_ABANDONED);
    }

    /// What was queued for a group before the network closed it is given
    /// up, never sent; another group's goes on.
    #[tokio::test]
    async fn what_waits_for_a_closed_group_never_leaves() {
        let (_clock, made) = setup();
        let (store, outbox) = made.await;
        let scoped = |group: &str, c: char| Outbound::PublishScoped {
            scope: Scope::Group { id: group.into() },
            event: WireEvent { id: EventId::parse(&c.to_string().repeat(64)).unwrap(), json: serde_json::json!({}) },
        };
        let closed = outbox.enqueue_message(scoped("closed", 'b')).await.unwrap();
        let open = outbox.enqueue_message(scoped("open", 'c')).await.unwrap();
        banned::group_replace(&store, &["closed".to_string()]).await.unwrap();
        let t = Scripted::new(vec![accepted()]);
        let report = outbox.pump(&t).await.unwrap();
        assert_eq!((report.published, report.abandoned), (1, 1));
        assert_eq!(*t.calls.lock().unwrap(), 1, "the closed group's never reached the transport");
        let r = row(&store, &closed).await;
        assert_eq!((r.state.as_str(), r.last_error.as_deref()), ("abandoned", Some(GROUP_BANNED)));
        assert_eq!(row(&store, &open).await.state, "published");
    }

    #[tokio::test]
    async fn publish_retries_with_backoff_until_a_relay_accepts() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue(publish()).await.unwrap();
        let t = Scripted::new(vec![offline(), answered("blocked: no"), accepted()]);

        // 1st pump: transport error → failed, retry in 5 s.
        assert_eq!(outbox.pump(&t).await.unwrap(), PumpReport { failed: 1, ..Default::default() });
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.next_retry_at, r.attempts, r.rejections), ("failed", 1_005, 1, 0));

        // Not due yet.
        assert_eq!(outbox.pump(&t).await.unwrap(), PumpReport::default());
        assert_eq!(*t.calls.lock().unwrap(), 1);

        // 2nd pump at +5 s: refused → failed, retry in 15 s; a row without a
        // deadline is never given up.
        *clock.0.lock().unwrap() = 1_005;
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
        let r = row(&store, &id).await;
        assert_eq!((r.next_retry_at, r.rejections), (1_005 + 15, 1));
        assert!(r.last_error.unwrap().contains("blocked"));

        // 3rd pump: accepted → published; same event id was resent each time.
        *clock.0.lock().unwrap() = 1_020;
        assert_eq!(outbox.pump(&t).await.unwrap().published, 1);
        assert_eq!(row(&store, &id).await.state, "published");
        assert_eq!(outbox.pending().await.unwrap(), 0);
        assert_eq!(*t.calls.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn a_message_waits_out_its_hour_on_a_network_that_is_down() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![offline()]);

        pump_until(&outbox, &t, &clock, 1_000 + MESSAGE_TTL_SECS - 1).await;
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.rejections), ("failed", 0), "still tried: {r:?}");

        *clock.0.lock().unwrap() = 1_000 + MESSAGE_TTL_SECS + 120;
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
        let r = row(&store, &id).await;
        assert_eq!(r.state, repo::STATE_ABANDONED);
        assert!(r.last_error.unwrap().starts_with("expired: "));
        assert_eq!(outbox.pending().await.unwrap(), 0);
        // Given up is not tried again.
        *clock.0.lock().unwrap() += 10_000;
        let calls = *t.calls.lock().unwrap();
        outbox.pump(&t).await.unwrap();
        assert_eq!(*t.calls.lock().unwrap(), calls);
    }

    #[tokio::test]
    async fn refusals_give_a_message_up_before_its_hour() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![answered("blocked: spam")]);
        for _ in 0..REFUSALS_BEFORE_FAILED - 1 {
            assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
            *clock.0.lock().unwrap() += 200;
        }
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
        let r = row(&store, &id).await;
        assert_eq!(r.state, repo::STATE_ABANDONED);
        assert!(r.last_error.unwrap().contains("blocked: spam"));
        assert!(*clock.0.lock().unwrap() < 1_000 + MESSAGE_TTL_SECS);
    }

    #[tokio::test]
    async fn rate_limits_and_silence_are_not_refusals() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![
            answered("rate-limited: slow down"),
            Ok(Ack { accepted_by: vec![], rejected_by: vec![] }),
            answered("timeout"),
            answered("rate-limited: slow down"),
        ]);
        for _ in 0..4 {
            outbox.pump(&t).await.unwrap();
            *clock.0.lock().unwrap() += 200;
        }
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.rejections), ("failed", 0));
    }

    /// Remembers what it was given; accepts the events it is told to.
    struct Picky {
        accepts: Mutex<Option<Vec<String>>>,
        sent: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Transport for Picky {
        async fn send(&self, out: Outbound) -> Result<Ack> {
            let Outbound::PublishOwn { event } = out else { panic!("a publish") };
            let id = event.id.as_hex().to_string();
            self.sent.lock().unwrap().push(id.clone());
            match &*self.accepts.lock().unwrap() {
                Some(only) if !only.contains(&id) => offline(),
                _ => accepted(),
            }
        }
        fn events(&self) -> mpsc::Receiver<RawEvent> {
            mpsc::channel(1).1
        }
        async fn status(&self) -> RelayStatusSnapshot {
            RelayStatusSnapshot::default()
        }
    }

    /// The pages of key envelopes of a group operation and the operation
    /// are queued as one, in their order. A process that dies when one of
    /// them has left finds the rest in the queue when it starts again:
    /// the same events, by their ids, nothing made anew.
    #[tokio::test]
    async fn what_is_queued_together_is_all_there_after_a_restart_and_leaves_as_the_same_events() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let ids: Vec<String> = ["1", "2", "3", "4"].iter().map(|c| c.repeat(64)).collect();
        let batch: Vec<Outbound> =
            ids.iter().map(|id| Outbound::PublishOwn { event: WireEvent { id: EventId::parse(id).unwrap(), json: serde_json::json!({ "id": id }) } }).collect();
        let local = outbox.enqueue_all(batch).await.unwrap();
        assert_eq!(local.len(), 4);
        // Tried in the order queued, though all of one second.
        let due: Vec<String> = repo::due(&store, 1_000, STALE_PUBLISHING_SECS).await.unwrap().into_iter().map(|r| r.local_id).collect();
        assert_eq!(due, local);
        // The first page leaves; then the process is gone.
        let t = Picky { accepts: Mutex::new(Some(vec![ids[0].clone()])), sent: Mutex::new(vec![]) };
        let report = outbox.pump(&t).await.unwrap();
        assert_eq!((report.published, report.failed), (1, 3));
        drop(outbox);
        // Started again over the same store: the three that did not leave
        // are there, and leave as the events they were.
        *clock.0.lock().unwrap() += 600;
        let outbox = Outbox::new(store.clone(), clock.clone());
        assert_eq!(outbox.pending().await.unwrap(), 3);
        let t = Picky { accepts: Mutex::new(None), sent: Mutex::new(vec![]) };
        let report = outbox.pump(&t).await.unwrap();
        assert_eq!((report.published, report.failed), (3, 0));
        let mut sent = t.sent.lock().unwrap().clone();
        sent.sort();
        assert_eq!(sent, ids[1..].to_vec());
        assert_eq!(outbox.pending().await.unwrap(), 0);
        // Nothing queued twice, nothing left behind.
        assert_eq!(outbox.pump(&t).await.unwrap(), PumpReport::default());
    }

    #[tokio::test]
    async fn what_is_not_a_message_is_never_given_up() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue(publish()).await.unwrap();
        let t = Scripted::new(vec![answered("blocked: no"), answered("blocked: no"), answered("blocked: no"), offline()]);
        pump_until(&outbox, &t, &clock, 1_000 + 3 * MESSAGE_TTL_SECS).await;
        let r = row(&store, &id).await;
        assert_eq!(r.state, "failed", "a control event or a deletion is tried until it leaves");
        assert_eq!(r.rejections, 3);
    }

    #[tokio::test]
    async fn a_wake_holds_the_deadline_back() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![offline()]);
        // The phone slept through the hour; it wakes, relays come back slowly.
        let woke = 1_000 + 5 * MESSAGE_TTL_SECS;
        *clock.0.lock().unwrap() = woke;
        outbox.hold_expiry(woke + 60);
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1, "a try, not given up");
        assert_eq!(row(&store, &id).await.state, "failed");
        *clock.0.lock().unwrap() = woke + 60;
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
    }

    #[tokio::test]
    async fn a_retry_gives_a_fresh_hour() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_message(publish()).await.unwrap();
        let t = Scripted::new(vec![offline()]);
        *clock.0.lock().unwrap() = 1_000 + MESSAGE_TTL_SECS;
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);

        let later = 1_000 + 2 * MESSAGE_TTL_SECS;
        *clock.0.lock().unwrap() = later;
        outbox.retry_now(&id).await.unwrap();
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.created_at, r.expires_at), ("queued", later, Some(later + MESSAGE_TTL_SECS)));
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1, "tried again, within its new hour");
    }

    #[tokio::test]
    async fn what_is_late_for_nothing_is_given_up_after_its_own_time() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let id = outbox.enqueue_for(publish(), 86_400).await.unwrap();
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.created_at, r.expires_at), ("queued", 1_000, Some(1_000 + 86_400)));

        let t = Scripted::new(vec![offline()]);
        *clock.0.lock().unwrap() = 1_000 + MESSAGE_TTL_SECS + 120;
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1, "a message's hour is not its time");
        *clock.0.lock().unwrap() = 1_000 + 86_400;
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
    }

    /// A hook that puts the event `to` in the place of the event `from`,
    /// fails while `fails` holds, and counts what it was shown.
    struct Swap {
        from: String,
        to: String,
        fails: Mutex<bool>,
        shown: Mutex<usize>,
    }

    #[async_trait]
    impl Reseal for Swap {
        async fn reseal(&self, _local_id: &str, out: &Outbound) -> Result<Option<Outbound>> {
            *self.shown.lock().unwrap() += 1;
            if *self.fails.lock().unwrap() {
                return Err(MessengerError::Invalid("the keys of the session are not here".into()));
            }
            let Outbound::PublishOwn { event } = out else { return Ok(None) };
            Ok((event.id.as_hex() == self.from).then(|| own(&self.to)))
        }
    }

    fn queued_id(r: &repo::OutboxRow) -> String {
        let Outbound::PublishOwn { event } = r.outbound().unwrap() else { panic!("a publish") };
        event.id.as_hex().to_string()
    }

    fn own(id: &str) -> Outbound {
        Outbound::PublishOwn { event: WireEvent { id: EventId::parse(id).unwrap(), json: serde_json::json!({ "id": id }) } }
    }

    /// Row 6 of the review of 2026-12-12: what the hook gives leaves in the
    /// place of what was queued and is the row's request from then on — a
    /// later try, after a restart too, sends it as stored, and the hook
    /// leaves it as it is. What the hook passes leaves unchanged.
    #[tokio::test]
    async fn a_request_sealed_anew_leaves_in_the_place_of_the_queued_one_and_stays_so() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let (old, new, other) = ("1".repeat(64), "2".repeat(64), "3".repeat(64));
        let swap = Arc::new(Swap { from: old.clone(), to: new.clone(), fails: Mutex::new(false), shown: Mutex::new(0) });
        outbox.set_reseal(swap.clone());
        let id = outbox.enqueue_message(own(&old)).await.unwrap();
        let passed = outbox.enqueue_message(own(&other)).await.unwrap();
        // The network is down for the first try.
        let t = Picky { accepts: Mutex::new(Some(vec![])), sent: Mutex::new(vec![]) };
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 2);
        let mut sent = t.sent.lock().unwrap().clone();
        sent.sort();
        assert_eq!(sent, [new.clone(), other.clone()], "the old event never left");
        let r = row(&store, &id).await;
        assert_eq!(queued_id(&r), new);
        assert_eq!((r.state.as_str(), r.attempts, r.expires_at), ("failed", 1, Some(1_000 + MESSAGE_TTL_SECS)), "its tries and hour as they were");
        assert_eq!(queued_id(&row(&store, &passed).await), other);
        // Started again over the same store: the stored one leaves.
        drop(outbox);
        *clock.0.lock().unwrap() += 30;
        let outbox = Outbox::new(store.clone(), clock.clone());
        outbox.set_reseal(swap.clone());
        let t = Picky { accepts: Mutex::new(None), sent: Mutex::new(vec![]) };
        assert_eq!(outbox.pump(&t).await.unwrap().published, 2);
        let mut sent = t.sent.lock().unwrap().clone();
        sent.sort();
        assert_eq!(sent, [new, other]);
        assert_eq!(*swap.shown.lock().unwrap(), 4, "shown before every try");
    }

    /// The hook could not tell (the keys of the session are not here):
    /// nothing leaves, the row is tried again as after a network that was
    /// down, and its hour still holds.
    #[tokio::test]
    async fn a_request_the_hook_could_not_look_at_does_not_leave_and_keeps_its_hour() {
        let (clock, made) = setup();
        let (store, outbox) = made.await;
        let old = "1".repeat(64);
        let swap = Arc::new(Swap { from: old.clone(), to: "2".repeat(64), fails: Mutex::new(true), shown: Mutex::new(0) });
        outbox.set_reseal(swap.clone());
        let id = outbox.enqueue_message(own(&old)).await.unwrap();
        let t = Picky { accepts: Mutex::new(None), sent: Mutex::new(vec![]) };
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
        assert!(t.sent.lock().unwrap().is_empty(), "neither the old nor a new one left");
        let r = row(&store, &id).await;
        assert_eq!((r.state.as_str(), r.rejections), ("failed", 0), "no refusal: {r:?}");
        assert!(r.last_error.as_deref().unwrap().starts_with("not sealed anew"));
        assert_eq!(queued_id(&r), old);
        // Past its hour it is given up as any message is.
        *clock.0.lock().unwrap() = 1_000 + MESSAGE_TTL_SECS;
        assert_eq!(outbox.pump(&t).await.unwrap().abandoned, 1);
        assert!(row(&store, &id).await.last_error.unwrap().starts_with("expired: not sealed anew"));
        // The user's retry, once the hook can tell: the new one leaves.
        *swap.fails.lock().unwrap() = false;
        outbox.retry_now(&id).await.unwrap();
        assert_eq!(outbox.pump(&t).await.unwrap().published, 1);
        assert_eq!(*t.sent.lock().unwrap(), ["2".repeat(64)]);
    }

    #[tokio::test]
    async fn subscriptions_succeed_without_relay_acks() {
        let store = Store::open_in_memory().await.unwrap();
        let outbox = Outbox::new(store, Arc::new(SystemClock));
        outbox.enqueue(Outbound::Unsubscribe { id: messenger_core::SubId("s".into()) }).await.unwrap();
        let t = Scripted::new(vec![Ok(Ack { accepted_by: vec![], rejected_by: vec![] })]);
        assert_eq!(outbox.pump(&t).await.unwrap().published, 1);
    }

    /// What a test waits for at most: far beyond what the thing takes.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(30);

    /// A relay that answers when the test lets it: each send is told as
    /// it starts (the id of its event) and waits for a permit.
    struct Gated {
        started: mpsc::UnboundedSender<String>,
        sent: Mutex<Vec<String>>,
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
            accepted()
        }
        fn events(&self) -> mpsc::Receiver<RawEvent> {
            mpsc::channel(1).1
        }
        async fn status(&self) -> RelayStatusSnapshot {
            RelayStatusSnapshot::default()
        }
    }

    fn note(n: u64) -> Outbound {
        Outbound::PublishOwn { event: WireEvent { id: EventId::parse(&format!("{n:064x}")).unwrap(), json: serde_json::json!({}) } }
    }

    /// A pass on a slow relay: what a batch sent is told after that batch,
    /// before the next batch goes, and a row queued while the first batch
    /// waits leaves in the second, ahead of the retries the pass had not
    /// reached yet; every row leaves once.
    #[tokio::test]
    async fn a_pass_tells_each_batch_and_takes_a_fresh_row_next() {
        let (_clock, s) = setup();
        let (store, outbox) = s.await;
        // Twenty rows that failed while the link was down, due again.
        for n in 1..=20 {
            let id = outbox.enqueue_message(note(n)).await.unwrap();
            repo::mark_publishing(&store, &id).await.unwrap();
            repo::mark_failed(&store, &id, "transport error: no relay connected", 1_000, false).await.unwrap();
        }
        let (started, mut starts) = mpsc::unbounded_channel();
        let gate = Arc::new(Gated { started, sent: Mutex::new(vec![]), open: tokio::sync::Semaphore::new(0) });
        let told: Arc<Mutex<Vec<(usize, usize)>>> = Arc::default();
        let pass = tokio::spawn({
            let (outbox, gate, told) = (outbox.clone(), gate.clone(), told.clone());
            async move {
                outbox
                    .pump_each(&*gate, |batch| {
                        told.lock().unwrap().push((batch.published, gate.sent.lock().unwrap().len()));
                        async {}
                    })
                    .await
                    .unwrap()
            }
        });
        // The first batch is on its way and held.
        for _ in 0..PUMP_CONCURRENCY {
            tokio::time::timeout(WAIT, starts.recv()).await.expect("a send of the first batch").unwrap();
        }
        assert!(told.lock().unwrap().is_empty(), "nothing told while the batch waits");
        let fresh = outbox.enqueue_message(note(99)).await.unwrap();
        gate.open.add_permits(PUMP_CONCURRENCY);
        // The second batch starts: the first was told before it.
        let first_of_second = tokio::time::timeout(WAIT, starts.recv()).await.expect("a send of the second batch").unwrap();
        assert_eq!(*told.lock().unwrap(), vec![(PUMP_CONCURRENCY, PUMP_CONCURRENCY)], "told after the first batch, before the second");
        assert_eq!(first_of_second, format!("{:064x}", 99), "the fresh row first");
        gate.open.add_permits(100);
        let report = tokio::time::timeout(WAIT, pass).await.expect("the pass ends").unwrap();
        assert_eq!(report.published, 21);
        let sent = gate.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 21, "each once: {sent:?}");
        assert_eq!(told.lock().unwrap().iter().map(|(n, _)| n).sum::<usize>(), 21);
        assert_eq!(told.lock().unwrap().len(), 3, "a call per batch");
        assert_eq!(row(&store, &fresh).await.state, "published");
    }

    /// The link came back: a row that failed for want of a link is due at
    /// once, whatever its backoff; one a relay refused keeps it.
    #[tokio::test]
    async fn the_link_back_sends_what_failed_for_want_of_a_link() {
        let (_clock, s) = setup();
        let (store, outbox) = s.await;
        let offline_id = outbox.enqueue_message(note(1)).await.unwrap();
        let t = Scripted::new(vec![offline()]);
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
        let refused_id = outbox.enqueue_message(note(2)).await.unwrap();
        let t = Scripted::new(vec![answered("blocked: no")]);
        assert_eq!(outbox.pump(&t).await.unwrap().failed, 1);
        for id in [&offline_id, &refused_id] {
            let r = row(&store, id).await;
            assert_eq!(r.state, "failed");
            assert!(r.next_retry_at > 1_000, "waits its backoff: {r:?}");
        }
        let t = Scripted::new(vec![accepted()]);
        assert_eq!(outbox.pump(&t).await.unwrap(), PumpReport::default(), "nothing is due yet");
        assert_eq!(outbox.link_back().await.unwrap(), 1);
        assert_eq!(outbox.pump(&t).await.unwrap().published, 1);
        assert_eq!(row(&store, &offline_id).await.state, "published");
        assert_eq!(row(&store, &refused_id).await.state, "failed", "a refusal waits its backoff");
    }
}
