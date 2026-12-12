// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! `IngressLoop`: consumes a transport's event stream, dedups, classifies,
//! dispatches. One per session; dropping the handle stops it.
//!
//! The body of the loop is [`Ingress::process`], so that the archive of the
//! conversation (`messenger-archive`, `internal/messenger-archive-plan.md`
//! §4.4) feeds what it restores through the very same steps: a wire event
//! as a relay would bring it, an opened gift wrap straight to the DM
//! handler ([`Ingress::process_opened`]). What the loop keeps it also
//! tells a [`KeptSink`], which is how the archive records it.

use crate::classify::{classify_noting_earlier, Classified, KIND_GIFT_WRAP, KIND_PQ_KEY, KIND_PRESENCE};
use crate::dispatch::{Dispatcher, EffectSink};
use async_trait::async_trait;
use messenger_core::envelope::{KIND_GROUP_KEY_PAGE, KIND_GROUP_TYPING, KIND_TYPING_WRAP};
use messenger_core::{Context, DmInbound, EventSource, Inbound, MetaInbound, RawEvent, Result, Timestamp};
use messenger_giftwrap::PqSlot;
use messenger_store::{banned, events_raw, pq_pending, servers, settings, Store};
use nostr::key::Keys;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Kinds that are not kept in `msg_events_raw`. A presence beat is
/// replaceable and comes twice a minute per contact: kept, it would pile up
/// forever, and a replay of one does no harm (its handler only moves
/// forward). A «typing» is ephemeral: the relays keep none, and one
/// heard twice shows the same word twice. A key record (kind 10390) is
/// kept in `msg_pq_keys` alone, and every copy a relay brings again must
/// reach its handler: it confirms the key (`confirmed_at`), which a seen
/// id would hide. A page of key envelopes of a group is asked for by its
/// id when the device needs it and passed by when it does not (one that
/// came before its operation, or before the key that opens it):
/// remembered as seen, the copy asked for later would never reach the
/// group handler, and a page taken twice changes nothing.
pub const TRANSIENT_KINDS: &[u16] = &[KIND_PRESENCE, KIND_TYPING_WRAP, KIND_GROUP_TYPING, KIND_PQ_KEY, KIND_GROUP_KEY_PAGE];

/// Whether an event of `kind` skips the dedup table.
pub fn is_transient(kind: u16) -> bool {
    TRANSIENT_KINDS.contains(&kind)
}

/// Counters for the status screen.
#[derive(Default)]
pub struct IngressStats {
    pub received: AtomicU64,
    pub duplicates: AtomicU64,
    pub dispatched: AtomicU64,
    pub dm: AtomicU64,
    pub ignored: AtomicU64,
}

impl IngressStats {
    pub fn snapshot(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.received.load(Ordering::Relaxed),
            self.duplicates.load(Ordering::Relaxed),
            self.dispatched.load(Ordering::Relaxed),
            self.dm.load(Ordering::Relaxed),
            self.ignored.load(Ordering::Relaxed),
        )
    }
}

/// What of a kept event the archive wants beside the wire event: the
/// opened wrap of a personal message (the wrap itself is not archived,
/// `internal/messenger-wire.md` §8), the group of a group event, or the
/// fact that it is a piece of the snapshot of my relations. Nothing else
/// the ingress keeps is archived (profiles, relay lists, follows).
#[derive(Clone, Debug)]
pub enum Kept {
    Dm(DmInbound),
    Group { group_id: String },
    Relations,
}

impl Kept {
    /// What the archive takes of `inbound`, before the dispatch consumes
    /// it; `None` for a family it does not keep.
    fn of(inbound: &Inbound) -> Option<Self> {
        match inbound {
            Inbound::Dm(dm) => Some(Self::Dm(dm.clone())),
            Inbound::Group(g) => Some(Self::Group { group_id: g.group_id.clone() }),
            Inbound::Meta(MetaInbound::Relations { .. }) => Some(Self::Relations),
            Inbound::Meta(_) | Inbound::Channel(_) | Inbound::Ignored { .. } => None,
        }
    }
}

/// Told of every event the ingress applied and kept in `msg_events_raw`
/// that came from the network (not one the archive replayed): the runtime
/// records it in the archive of the conversation. Called after the row is
/// written, so what it hears is what the device holds.
#[async_trait]
pub trait KeptSink: Send + Sync {
    async fn kept(&self, raw: &RawEvent, what: Kept, received_at: Timestamp);
}

/// What became of one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Processed {
    /// Handled and, when its kind is kept, written as seen.
    Applied,
    /// Seen before: nothing done.
    Duplicate,
    /// Nothing takes it (no handler, unparseable, not for us, a closed
    /// group, a group's event by a relay not its server's).
    Ignored,
    /// Its handler failed; it is left unseen, so a later copy is taken.
    Failed,
    /// A hybrid gift wrap to me that this device cannot open now: kept in
    /// `msg_pq_pending`, left unseen, tried again when the post-quantum
    /// secret of the account changes ([`Ingress::retry_sealed`]).
    Sealed,
}

/// What [`Ingress::retry_sealed`] came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retried {
    /// Wraps tried with the key held now.
    pub tried: u64,
    /// Of them, those that wait no more: opened, or refused for good.
    pub done: u64,
    /// Of them, those whose handling failed (a store that could not run, a
    /// handler that did): they stay as they were, not tried, and the
    /// caller comes again for them.
    pub failed: u64,
    /// The messages they brought that landed in a chat as not read yet
    /// (`messenger_core::inbound::waited_landed`): what the person is told
    /// once, after the round, since none of them rang.
    pub landed: u64,
}

/// The steps one event goes through: dedup, classify, dispatch, keep. One
/// per session, shared by the loop that reads the relays and by the replay
/// of the archive. Events go through one at a time (`gate`), as they did
/// when the loop alone fed them: a duplicate always finds the row of the
/// first copy, whichever side brought it.
pub struct Ingress {
    store: Store,
    keys: Option<Keys>,
    /// The post-quantum key of this device, as whoever watches the secret
    /// of the account last set it: a hybrid gift wrap opens with it.
    pq: PqSlot,
    dispatcher: Arc<Dispatcher>,
    ctx: Context,
    sink: Arc<dyn EffectSink>,
    kept: Option<Arc<dyn KeptSink>>,
    gate: tokio::sync::Mutex<()>,
    pub stats: Arc<IngressStats>,
}

impl Ingress {
    /// Nothing goes through while the guard is held, and what goes
    /// through is done, its row of seen written: the removal of a server
    /// (`MessengerRuntime::server_remove_private`) takes it, so an event
    /// of it applied around the removal neither lands after it nor stays
    /// seen without its message.
    pub async fn hold(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gate.lock().await
    }

    /// One wire event, as a relay brings it, or as the archive replays it
    /// (`EventSource::Archive`).
    pub async fn process(&self, raw: RawEvent) -> Processed {
        self.process_checked(raw).await.unwrap_or(Processed::Failed)
    }

    /// [`Ingress::process`] with the error of a failure instead of
    /// [`Processed::Failed`], which it never returns: the replay of the
    /// archive stops on a store that could not run (`Storage`) and tries
    /// again, and leaves behind only an event refused for good.
    pub async fn process_checked(&self, raw: RawEvent) -> Result<Processed> {
        let _one_at_a_time = self.gate.lock().await;
        let st = &self.stats;
        st.received.fetch_add(1, Ordering::Relaxed);
        let kept = !is_transient(raw.kind);
        if kept {
            match events_raw::contains(&self.store, &raw.id).await {
                Ok(false) => {}
                Ok(true) => {
                    st.duplicates.fetch_add(1, Ordering::Relaxed);
                    // Seen another way since it was kept to wait (the
                    // archive brought its message): it waits no more.
                    if raw.kind == KIND_GIFT_WRAP && is_hybrid_wrap(&raw) {
                        self.waits_no_more(&raw.id).await?;
                    }
                    return Ok(Processed::Duplicate);
                }
                Err(e) => {
                    eprintln!("messenger ingress: dedup store failed: {e}");
                    return Err(e);
                }
            }
        }
        // A gift wrap that came while locked was not read: it stays
        // unseen, and the history sync after unlock brings it again.
        let unread = self.keys.is_none() && raw.kind == KIND_GIFT_WRAP;
        let held = self.pq.get();
        let tag = held.as_ref().map(|h| h.tag.as_str());
        // A hybrid wrap that waits already (`msg_pq_pending`): a copy a
        // relay brings again is not tried with the key that did not open
        // it, nor without a key when none was held.
        let hybrid_wrap = raw.kind == KIND_GIFT_WRAP && self.keys.is_some() && is_hybrid_wrap(&raw);
        let waits = if hybrid_wrap { pq_pending::waits(&self.store, &raw.id).await? } else { None };
        // A note of the channels (`CHANNELS_MARK`) is theirs: it never
        // waits here, and one an earlier build kept goes through below
        // and leaves the table.
        let channels = hybrid_wrap && is_channels(&raw);
        if !channels && waits.as_ref().is_some_and(|w| w.kept && w.tried.as_deref() == tag) {
            return Ok(Processed::Sealed);
        }
        let (classified, earlier) = classify_noting_earlier(&raw, self.keys.as_ref(), messenger_giftwrap::Kems::of(held.as_deref()));
        let inbound = match classified {
            Classified::Is(inbound) => inbound,
            // A hybrid note of the channels that does not open here: the
            // channels keep their own to wait for the secret
            // (`cm_sealed_wraps`), and it will never be a message. The
            // messenger neither keeps nor counts it: it is seen and
            // passed by, as the same note is when it opens.
            Classified::Sealed if channels => Inbound::ignored(KIND_GIFT_WRAP, REASON_CHANNELS),
            // A hybrid wrap to me that does not open now is kept as it
            // came, not marked seen: once the secret of the account is
            // here it goes through these very steps again.
            Classified::Sealed => {
                self.keep_sealed(&raw, tag).await?;
                return Ok(Processed::Sealed);
            }
        };
        // An event of a group the network closes (`banned_groups` of
        // the manifest) is neither handled nor kept as seen: when the
        // ban lifts, the next history sync brings it again.
        if let Inbound::Group(g) = &inbound {
            if banned::group_contains(&self.store, &g.group_id).await.unwrap_or(false) {
                st.ignored.fetch_add(1, Ordering::Relaxed);
                return Ok(Processed::Ignored);
            }
            // A group lives on its server, and only there
            // (`servers::group_heard_on`): its event by another
            // relay is not taken, nor kept as seen, so the copy of
            // the group's own server is taken when it comes. One of
            // the archive was heard there by the device that kept it.
            if !servers::group_heard_on(&self.store, &g.group_id, &g.envelope.source).await.unwrap_or(true) {
                eprintln!("messenger ingress: an event of a group by a relay not of the group's server, dropped");
                st.ignored.fetch_add(1, Ordering::Relaxed);
                return Ok(Processed::Ignored);
            }
        }
        // A wrap of a private chat on a server this device does not have
        // (one just removed, or not yet put in again) has no chat here:
        // it is not taken, nor kept as seen, so the history of the server
        // put in again brings it.
        if let Inbound::Dm(dm) = &inbound {
            if !servers::dm_heard_on(&self.store, dm.srv.as_deref(), &dm.envelope.source).await.unwrap_or(true) {
                eprintln!("messenger ingress: a wrap of a private chat on a server this device does not have, left unseen");
                st.ignored.fetch_add(1, Ordering::Relaxed);
                return Ok(Processed::Ignored);
            }
        }
        let ignored = matches!(inbound, Inbound::Ignored { .. });
        // A wrap a key of before opened (decision D21): counted once it
        // is seen (`crate::earlier`).
        let earlier_from = match &inbound {
            Inbound::Dm(dm) if earlier => Some(dm.sender.clone()),
            _ => None,
        };
        match &inbound {
            Inbound::Dm(_) => {
                st.dm.fetch_add(1, Ordering::Relaxed);
            }
            Inbound::Ignored { .. } => {
                st.ignored.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
        st.dispatched.fetch_add(1, Ordering::Relaxed);
        // The archive takes nothing that came from the archive.
        let archived = if kept && raw.source != EventSource::Archive { Kept::of(&inbound) } else { None };
        // Seen only once applied: an event whose handler failed is
        // taken again from the next copy. Events come one at a
        // time, so a duplicate still finds the row of the first.
        // Under the gate nothing waits for a relay (`inbound::as_gated`).
        messenger_core::inbound::as_gated(self.dispatcher.dispatch_checked(inbound, &self.ctx, self.sink.as_ref())).await?;
        if kept && !unread {
            match events_raw::insert_if_new(&self.store, &raw).await {
                Ok(true) => {
                    if let (Some(what), Some(sink)) = (archived, &self.kept) {
                        sink.kept(&raw, what, self.ctx.clock.now()).await;
                    }
                    if let Some(from) = &earlier_from {
                        if let Err(e) = crate::earlier::note(&self.store, from, self.ctx.clock.now().secs()).await {
                            eprintln!("messenger ingress: a wrap opened by a key of before not counted: {e}");
                        }
                    }
                }
                Ok(false) => {}
                Err(e) => eprintln!("messenger ingress: dedup store failed: {e}"),
            }
        }
        // A wrap that waited is done with: opened, or refused for good.
        if waits.is_some() && !unread {
            pq_pending::remove(&self.store, &raw.id).await?;
        }
        Ok(if ignored { Processed::Ignored } else { Processed::Applied })
    }

    /// The wrap `id` is seen: if it was kept to wait (`msg_pq_pending`),
    /// or named there as one of this device, its row goes. Read first: a
    /// wrap that waits is rare, and one seen is not worth a write.
    async fn waits_no_more(&self, id: &messenger_core::EventId) -> Result<()> {
        if pq_pending::waits(&self.store, id).await?.is_some() {
            pq_pending::remove(&self.store, id).await?;
        }
        Ok(())
    }

    /// Keeps a hybrid wrap that did not open (`msg_pq_pending`), unless
    /// its own expiration (NIP-40) passed already. `tag` names the key
    /// that did not open it, `None` when none is held.
    async fn keep_sealed(&self, raw: &RawEvent, tag: Option<&str>) -> Result<()> {
        let now = self.ctx.clock.now().secs();
        let expires_at = expiration_of(raw);
        if expires_at.is_some_and(|at| at <= now) {
            pq_pending::remove(&self.store, &raw.id).await?;
            return Ok(());
        }
        let put = pq_pending::put(&self.store, raw, expires_at, tag, now).await?;
        if put.dropped > 0 {
            eprintln!(
                "messenger ingress: {} gift wraps that waited for the post-quantum secret were dropped, the oldest of the fullest day: too many wait",
                put.dropped
            );
        }
        Ok(())
    }

    /// The wraps that wait (`msg_pq_pending`) go through the steps again,
    /// in the order they came, each once for the keys held now; without a
    /// key nothing is tried (the wraps past their term still go). One that
    /// opens is handled as history (`EventSource::Sync`: it rings nothing)
    /// and as a wrap that waited (`messenger_core::inbound::as_waited`: an
    /// incoming message it brings is not read yet, whatever its date, and
    /// is counted in [`Retried::landed`]), is kept as seen and told to the
    /// archive as any other; one that
    /// still does not open stays, marked with these keys. Wraps past their
    /// own expiration or kept too long are swept first and not tried: they
    /// go a day after a sweep first found them so, never on one reading of
    /// the clock (`pq_pending::prune`). A wrap whose handling failed stays as it
    /// was, not tried, and is counted ([`Retried::failed`]): the caller
    /// comes again for it.
    ///
    /// **None is missed.** The keys are read once nothing is on its way
    /// through (`gate`): a wrap that was being kept under the keys of
    /// before, or under none, while these came is in the table by then,
    /// and every wrap after it is tried with these as it comes
    /// (`process_checked` reads the keys with the gate held). A change of
    /// the keys during the pass is another call of the caller's.
    pub async fn retry_sealed(&self) -> Result<Retried> {
        pq_pending::prune(&self.store, self.ctx.clock.now().secs()).await?;
        let tag = {
            let _nothing_on_its_way = self.gate.lock().await;
            self.pq.tag()
        };
        let Some(tag) = tag else { return Ok(Retried::default()) };
        let mut out = Retried::default();
        let landed = Arc::new(AtomicU64::new(0));
        let mut after = 0;
        loop {
            let page = pq_pending::untried(&self.store, &tag, after, RETRY_PAGE).await?;
            let Some(last) = page.last() else { break };
            after = last.0;
            for (seq, raw) in page {
                // A row that does not read as an event never will.
                let Some(mut raw) = raw else {
                    pq_pending::remove_seq(&self.store, seq).await?;
                    continue;
                };
                if let EventSource::Relay { url } = raw.source {
                    raw.source = EventSource::Sync { url };
                }
                out.tried += 1;
                // As a wrap that waited: its message is history to all
                // that tells live from old, and not read yet to the chat.
                match messenger_core::inbound::as_waited(landed.clone(), self.process_checked(raw)).await {
                    Ok(Processed::Sealed) => {}
                    Ok(_) => out.done += 1,
                    Err(e) => {
                        out.failed += 1;
                        eprintln!("messenger ingress: a gift wrap that waited was not handled: {e}");
                    }
                }
            }
        }
        out.landed = landed.load(Ordering::SeqCst);
        Ok(out)
    }

    /// What a build from before the hybrid wrap marked as seen without
    /// reading it comes back to wait. Such a build took a hybrid wrap for
    /// one it could not read and kept its id in `msg_events_raw`, so no
    /// relay brings it again and nothing would ever try it. Once per
    /// account ([`KEY_SEEN_SWEEP`]; a pass cut short goes on from the row
    /// it reached), a page of the table at a time with nothing else on
    /// its way through: every row of a gift wrap that is framed as hybrid,
    /// names me in its `p` tag, is not the stand-in of a message the
    /// archive brought (`stub_of_opened`) and is not past its own
    /// expiration moves to `msg_pq_pending`, not tried
    /// (`pq_pending::put_from_seen`: the bounds hold, and the rows go in
    /// the order they came, so over a bound the newest stay). How many
    /// moved; the caller tries them ([`Ingress::retry_sealed`]).
    ///
    /// Nothing tells such a wrap from one a build that knew the hybrid
    /// form opened and applied: those move too, open again and reach
    /// their handlers a second time, as on a device that syncs its history
    /// anew. A message is then a copy of a row held (by the id of its
    /// rumor), a note is applied as a history sync applies it, and the
    /// wrap is seen again.
    pub async fn reclaim_seen(&self) -> Result<u64> {
        let mut after: i64 = match settings::get(&self.store, KEY_SEEN_SWEEP).await?.as_deref() {
            Some(SEEN_PASS_DONE) => return Ok(0),
            Some(row) => row.parse().unwrap_or(0),
            None => 0,
        };
        let me = &self.ctx.my_pubkey;
        let mut moved = 0;
        loop {
            let _nothing_on_its_way = self.gate.lock().await;
            let page = events_raw::page_after(&self.store, &[KIND_GIFT_WRAP], after, SEEN_PAGE).await?;
            let Some(last) = page.last().map(|(row, ..)| *row) else { break };
            let now = self.ctx.clock.now().secs();
            for (_, raw, _) in &page {
                // A note of the channels is not the messenger's to keep.
                if raw.json["archive"] == true || !is_hybrid_wrap(raw) || !names(raw, me) || is_channels(raw) {
                    continue;
                }
                let expires_at = expiration_of(raw);
                if expires_at.is_some_and(|at| at <= now) {
                    continue;
                }
                pq_pending::put_from_seen(&self.store, raw, expires_at, now).await?;
                moved += 1;
            }
            after = last;
            settings::set(&self.store, KEY_SEEN_SWEEP, &after.to_string()).await?;
        }
        settings::set(&self.store, KEY_SEEN_SWEEP, SEEN_PASS_DONE).await?;
        Ok(moved)
    }

    /// A personal message the archive restores: the wrap was opened on
    /// the device that recorded it, so it goes straight to the DM handler
    /// (under the same lock per peer the dispatcher keeps), as history
    /// (`EventSource::Archive`). Once applied, a row stands in for the
    /// wrap in `msg_events_raw`, by its id and wire time, so that the
    /// reconciliation with the relays (`dm_local_set`) does not ask for
    /// it again (plan §9 D8); its `raw_json` holds no wrap, and what
    /// reads one (the proofs of a report) treats it as a wrap gone.
    pub async fn process_opened(&self, inbound: DmInbound) -> Processed {
        self.process_opened_checked(inbound).await.unwrap_or(Processed::Failed)
    }

    /// [`Ingress::process_opened`] with the error of a failure, as
    /// [`Ingress::process_checked`].
    pub async fn process_opened_checked(&self, inbound: DmInbound) -> Result<Processed> {
        let _one_at_a_time = self.gate.lock().await;
        let st = &self.stats;
        st.received.fetch_add(1, Ordering::Relaxed);
        match events_raw::contains(&self.store, &inbound.envelope.wire_id).await {
            Ok(false) => {}
            Ok(true) => {
                st.duplicates.fetch_add(1, Ordering::Relaxed);
                self.waits_no_more(&inbound.envelope.wire_id).await?;
                return Ok(Processed::Duplicate);
            }
            Err(e) => {
                eprintln!("messenger ingress: dedup store failed: {e}");
                return Err(e);
            }
        }
        let stub = stub_of_opened(&inbound);
        let wire_id = stub.id.clone();
        st.dm.fetch_add(1, Ordering::Relaxed);
        st.dispatched.fetch_add(1, Ordering::Relaxed);
        messenger_core::inbound::as_gated(self.dispatcher.dispatch_checked(Inbound::Dm(inbound), &self.ctx, self.sink.as_ref())).await?;
        if let Err(e) = events_raw::insert_if_new(&self.store, &stub).await {
            eprintln!("messenger ingress: dedup store failed: {e}");
        }
        // The wrap of this message, kept to wait on this device: its
        // message is here, and a relay that brings the wrap again finds
        // the row above.
        self.waits_no_more(&wire_id).await?;
        Ok(Processed::Applied)
    }
}

/// How many waiting wraps [`Ingress::retry_sealed`] reads at a time.
const RETRY_PAGE: i64 = 200;

/// The setting of the pass over what earlier builds marked as seen
/// ([`Ingress::reclaim_seen`]): the row of `msg_events_raw` it reached, or
/// [`SEEN_PASS_DONE`]. Of the account: gone with it, as the table is.
pub const KEY_SEEN_SWEEP: &str = "pq.seen_pass";
const SEEN_PASS_DONE: &str = "done";
/// How many rows of `msg_events_raw` the pass reads at a time.
const SEEN_PAGE: i64 = 200;

/// Whether `raw` names `whom` in a `p` tag.
fn names(raw: &RawEvent, whom: &messenger_core::PubKey) -> bool {
    raw.json["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t[0] == "p" && t[1].as_str() == Some(whom.as_hex())))
}

/// The mark on the outside of every gift wrap of the channels of
/// communities, `["channel", "1"]`. The word is theirs
/// (`communities_core::notes::PUSH_MARK`; the builders of the messenger
/// write it as `messenger_dm::pushtags::CHANNEL`, and the push server and
/// the push handler read it); the ingress depends on neither crate, so it
/// is repeated here. A wrap that carries it is a note of the channels
/// whatever it holds, and no key is needed to tell.
const CHANNELS_MARK: &str = "channel";

/// Why a hybrid note of the channels that did not open is passed by.
const REASON_CHANNELS: &str = "a note of the channels sealed to a key not held: the channels keep it";

/// Whether the outside of `raw` carries [`CHANNELS_MARK`].
fn is_channels(raw: &RawEvent) -> bool {
    raw.json["tags"].as_array().is_some_and(|tags| tags.iter().any(|t| t[0] == CHANNELS_MARK && t[1] == "1"))
}

/// Whether the `content` of `raw` is framed as the hybrid outer layer.
fn is_hybrid_wrap(raw: &RawEvent) -> bool {
    raw.json["content"].as_str().is_some_and(messenger_giftwrap::is_hybrid)
}

/// The NIP-40 expiration on the outside of `raw`, unix seconds.
fn expiration_of(raw: &RawEvent) -> Option<i64> {
    raw.json["tags"].as_array()?.iter().find(|t| t[0] == "expiration").and_then(|t| t[1].as_str()?.parse().ok())
}

/// The row that stands for the wrap of an opened message the archive
/// replayed: the wrap's id and time, kind 1059; the source names the
/// private server of the chat (`EventSource::Server`) so that the local
/// set of that server's reconciliation lists it and the home set's does
/// not, or the archive for the home chat. The JSON is a marker, not an
/// event: `{"id", "kind", "created_at", "archive": true}`.
pub fn stub_of_opened(inbound: &DmInbound) -> RawEvent {
    let id = inbound.envelope.wire_id.clone();
    let created_at = inbound.envelope.wire_created_at;
    RawEvent {
        json: serde_json::json!({ "id": id.as_hex(), "kind": KIND_GIFT_WRAP, "created_at": created_at.secs(), "archive": true }),
        id,
        kind: KIND_GIFT_WRAP,
        pubkey: inbound.sender.clone(),
        created_at,
        source: match &inbound.srv {
            Some(server) => EventSource::Server { id: server.clone() },
            None => EventSource::Archive,
        },
    }
}

pub struct IngressLoop {
    handle: JoinHandle<()>,
    ingress: Arc<Ingress>,
    pub stats: Arc<IngressStats>,
}

impl IngressLoop {
    /// `keys` opens gift wraps; `None` means DMs are ignored until the host
    /// unlocks (the loop is restarted by the runtime when that happens).
    /// `pq` holds the post-quantum key of this device, which a hybrid wrap
    /// needs beside `keys`: whoever watches the secret of the account sets
    /// it, and a hybrid wrap that came while it held none, or another key,
    /// waits (`msg_pq_pending`, [`Ingress::retry_sealed`]).
    /// `kept` hears of every event kept (the archive); `None` tells nobody.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        mut events: mpsc::Receiver<RawEvent>,
        store: Store,
        keys: Option<Keys>,
        pq: PqSlot,
        dispatcher: Arc<Dispatcher>,
        ctx: Context,
        sink: Arc<dyn EffectSink>,
        kept: Option<Arc<dyn KeptSink>>,
    ) -> Self {
        let stats = Arc::new(IngressStats::default());
        let ingress = Arc::new(Ingress { store, keys, pq, dispatcher, ctx, sink, kept, gate: tokio::sync::Mutex::new(()), stats: stats.clone() });
        let steps = ingress.clone();
        let handle = tokio::spawn(async move {
            while let Some(raw) = events.recv().await {
                steps.process(raw).await;
            }
        });
        Self { handle, ingress, stats }
    }

    /// The steps the loop feeds, for whoever feeds events by another way
    /// (the replay of the archive).
    pub fn ingress(&self) -> Arc<Ingress> {
        self.ingress.clone()
    }

    pub fn abort(&self) {
        self.handle.abort();
    }
}

impl Drop for IngressLoop {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use messenger_core::traits::{SystemClock, UiEvent};
    use messenger_core::{Ack, EventId, EventSource, Outbound, PubKey, RelayUrl, Result, Timestamp};
    use nostr::nips::nip17::PrivateDirectMessageBuilder;
    use nostr::prelude::*;
    use std::sync::Mutex;
    use std::time::Duration;

    struct Sink(Mutex<Vec<UiEvent>>);
    #[async_trait]
    impl EffectSink for Sink {
        async fn send(&self, _: Outbound) -> Result<Ack> {
            Ok(Ack { accepted_by: vec![], rejected_by: vec![] })
        }
        fn emit(&self, e: UiEvent) {
            self.0.lock().unwrap().push(e);
        }
        fn notify(&self, _: messenger_core::Notice) {}
    }

    fn raw_of(event: &Event) -> RawEvent {
        RawEvent {
            id: EventId::parse(&event.id.to_hex()).unwrap(),
            kind: event.kind.as_u16(),
            pubkey: PubKey::parse(&event.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(event.created_at.as_secs() as i64),
            json: serde_json::to_value(event).unwrap(),
            source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
        }
    }

    /// Every one of the first `n` events the loop was given is done with.
    /// The loop takes them one at a time under its gate and counts each as
    /// received once it holds the gate, so when the count is `n` the last
    /// of them has begun, and the gate is free again only once it ended.
    /// No time is guessed: what was not taken by then never will be.
    async fn settled(lp: &IngressLoop, n: u64) {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while lp.stats.snapshot().0 < n {
            assert!(std::time::Instant::now() < until, "the loop took {} of {n} events", lp.stats.snapshot().0);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(lp.ingress().hold().await);
    }

    #[tokio::test]
    async fn loop_dedups_and_counts() {
        let store = Store::open_in_memory().await.unwrap();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let (tx, rx) = mpsc::channel(8);
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let ctx = Context {
            my_pubkey: PubKey::parse(&bob.public_key().to_hex()).unwrap(),
            session_started_at: Timestamp(0),
            clock: Arc::new(SystemClock),
        };
        let lp = IngressLoop::spawn(rx, store, Some(bob.clone()), PqSlot::default(), Arc::new(Dispatcher::new()), ctx, sink.clone(), None);

        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), "x").finalize(&alice).unwrap();
        let note = EventBuilder::new(Kind::from(1u16), "n").finalize(&alice).unwrap();
        tx.send(raw_of(&wrap)).await.unwrap();
        tx.send(raw_of(&wrap)).await.unwrap(); // duplicate
        tx.send(raw_of(&note)).await.unwrap();
        settled(&lp, 3).await;

        let (received, dups, dispatched, dm, ignored) = lp.stats.snapshot();
        assert_eq!((received, dups, dispatched, dm, ignored), (3, 1, 2, 1, 1));
        // No DM handler registered → reported as ignored to the sink, plus the kind-1 note.
        assert_eq!(sink.0.lock().unwrap().len(), 2);
        drop(lp);
    }

    #[test]
    fn only_presence_beats_are_transient() {
        assert!(is_transient(KIND_PRESENCE));
        for kind in [0u16, 3, 9, 14, 1009, 1059, 10002, 10050, 30078, 30079] {
            assert!(!is_transient(kind), "kind {kind}");
        }
    }

    /// A page of key envelopes that came when the device could not take
    /// it (before its operation, or before the key that opens it) is not
    /// remembered as seen: the copy the device asks for later reaches the
    /// handler again.
    #[tokio::test]
    async fn a_page_of_key_envelopes_is_handed_on_every_time_it_comes() {
        let store = Store::open_in_memory().await.unwrap();
        let me = Keys::generate();
        let (tx, rx) = mpsc::channel(8);
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let ctx = Context { my_pubkey: PubKey::parse(&me.public_key().to_hex()).unwrap(), session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me), PqSlot::default(), Arc::new(Dispatcher::new()), ctx, sink, None);
        let event = |kind: u16| {
            EventBuilder::new(Kind::from(kind), "cipher")
                .tag(Tag::parse(["h", &"a".repeat(64)]).unwrap())
                .tag(Tag::parse(["k", &"b".repeat(32)]).unwrap())
                .finalize(&Keys::generate())
                .unwrap()
        };
        let page = event(KIND_GROUP_KEY_PAGE);
        let word = event(messenger_core::envelope::KIND_GROUP_JOURNAL);
        for e in [&page, &page, &page, &word, &word] {
            tx.send(raw_of(e)).await.unwrap();
        }
        settled(&lp, 5).await;
        let (received, dups, dispatched, _, _) = lp.stats.snapshot();
        assert_eq!((received, dups, dispatched), (5, 1, 4), "the page three times, the word of the journal once");
        assert!(!events_raw::contains(&store, &raw_of(&page).id).await.unwrap());
        assert!(events_raw::contains(&store, &raw_of(&word).id).await.unwrap());
        drop(lp);
    }

    /// A page of key envelopes is never a gift wrap that waits, whatever
    /// its content looks like: one framed as a hybrid wrap and addressed
    /// to me, on a device without the post-quantum secret, is handed on
    /// every time it comes and nothing of it is kept among the wraps that
    /// wait (`msg_pq_pending`); a gift wrap of the same content does wait.
    #[tokio::test]
    async fn a_page_framed_as_a_hybrid_wrap_is_a_page_and_does_not_wait() {
        let store = Store::open_in_memory().await.unwrap();
        let me = Keys::generate();
        let (tx, rx) = mpsc::channel(8);
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let ctx = Context { my_pubkey: PubKey::parse(&me.public_key().to_hex()).unwrap(), session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me.clone()), PqSlot::default(), Arc::new(Dispatcher::new()), ctx, sink, None);
        let framed = format!("UAAA{}", "A".repeat(1_600));
        assert!(messenger_giftwrap::is_hybrid(&framed));
        let event = |kind: u16| {
            EventBuilder::new(Kind::from(kind), framed.as_str())
                .tag(Tag::parse(["h", &"a".repeat(64)]).unwrap())
                .tag(Tag::parse(["k", &"b".repeat(32)]).unwrap())
                .tag(Tag::public_key(me.public_key()))
                .finalize(&Keys::generate())
                .unwrap()
        };
        let page = event(KIND_GROUP_KEY_PAGE);
        let wrap = event(KIND_GIFT_WRAP);
        for e in [&page, &page, &wrap, &page] {
            tx.send(raw_of(e)).await.unwrap();
        }
        settled(&lp, 4).await;
        let (received, dups, dispatched, _, _) = lp.stats.snapshot();
        assert_eq!((received, dups, dispatched), (4, 0, 3), "the page each of the three times; the wrap waits");
        assert!(pq_pending::waits(&store, &raw_of(&page).id).await.unwrap().is_none(), "a page never waits as a wrap");
        assert!(pq_pending::waits(&store, &raw_of(&wrap).id).await.unwrap().is_some_and(|w| w.kept));
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1);
        assert!(!events_raw::contains(&store, &raw_of(&page).id).await.unwrap());
        drop(lp);
    }

    /// What the archive takes of an inbound: the opened wrap, the group
    /// of a group event, the fact of a piece of the snapshot; nothing of
    /// a profile, a relay list or what is ignored.
    #[test]
    fn the_archive_takes_messages_groups_and_the_snapshot() {
        let dm = DmInbound {
            envelope: messenger_core::inbound::Envelope {
                wire_id: messenger_core::EventId::parse(&"1".repeat(64)).unwrap(),
                source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
                wire_created_at: Timestamp(7),
            },
            rumor_id: messenger_core::EventId::parse(&"2".repeat(64)).unwrap(),
            sender: PubKey::parse(&"a".repeat(64)).unwrap(),
            recipients: vec![],
            created_at: Timestamp(5),
            content: "x".into(),
            reply_to: None,
            rumor_kind: 14,
            srv: Some("srv1".into()),
            hybrid: false,
        };
        assert!(matches!(Kept::of(&Inbound::Dm(dm.clone())), Some(Kept::Dm(_))));
        let stub = stub_of_opened(&dm);
        assert_eq!((stub.kind, stub.created_at, &stub.id), (KIND_GIFT_WRAP, Timestamp(7), &dm.envelope.wire_id));
        assert_eq!(stub.source, EventSource::Server { id: "srv1".into() }, "listed on the side of its server");
        assert_eq!(stub.json["archive"], true);
        let at_home = DmInbound { srv: None, ..dm };
        assert_eq!(stub_of_opened(&at_home).source, EventSource::Archive);

        let group = Inbound::Group(messenger_core::GroupInbound {
            envelope: at_home.envelope.clone(),
            group_id: "g".into(),
            sender: at_home.sender.clone(),
            created_at: Timestamp(5),
            kind: 9,
            key_id: None,
            ciphertext: String::new(),
            reply_to: None,
        });
        assert!(matches!(Kept::of(&group), Some(Kept::Group { group_id }) if group_id == "g"));
        let author = at_home.sender.clone();
        let relations = Inbound::Meta(MetaInbound::Relations {
            author: author.clone(),
            id: at_home.envelope.wire_id.clone(),
            created_at: Timestamp(5),
            page: 0,
            content: String::new(),
        });
        assert!(matches!(Kept::of(&relations), Some(Kept::Relations)));
        let profile = Inbound::Meta(MetaInbound::Profile { author, created_at: Timestamp(5), content: String::new() });
        assert!(Kept::of(&profile).is_none());
        assert!(Kept::of(&Inbound::ignored(1, "x")).is_none());
    }

    #[tokio::test]
    async fn presence_beats_are_dispatched_but_never_kept() {
        let store = Store::open_in_memory().await.unwrap();
        let me = Keys::generate();
        let presence = Keys::generate();
        let (tx, rx) = mpsc::channel(8);
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let ctx = Context {
            my_pubkey: PubKey::parse(&me.public_key().to_hex()).unwrap(),
            session_started_at: Timestamp(0),
            clock: Arc::new(SystemClock),
        };
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me.clone()), PqSlot::default(), Arc::new(Dispatcher::new()), ctx, sink.clone(), None);

        let beat = EventBuilder::new(Kind::from(KIND_PRESENCE), "")
            .tag(Tag::parse(["d", crate::classify::PRESENCE_D]).unwrap())
            .finalize(&presence)
            .unwrap();
        let note = EventBuilder::new(Kind::from(1u16), "n").finalize(&presence).unwrap();
        tx.send(raw_of(&beat)).await.unwrap();
        tx.send(raw_of(&beat)).await.unwrap(); // a replay goes through
        tx.send(raw_of(&note)).await.unwrap();
        settled(&lp, 3).await;

        let (received, dups, dispatched, _, _) = lp.stats.snapshot();
        assert_eq!((received, dups, dispatched), (3, 0, 3));
        assert_eq!(events_raw::count(&store).await.unwrap(), 1, "only the kind-1 note is kept");
        drop(lp);
    }

    /// A group handler that counts what reached it.
    #[derive(Default)]
    struct Groups(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl messenger_core::Handler<messenger_core::GroupInbound> for Groups {
        async fn handle(&self, _: messenger_core::GroupInbound, _: &Context) -> Result<Vec<messenger_core::Effect>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        }
    }

    /// An event of a group the network closes is neither handled nor kept
    /// as seen, so the copy that comes after the ban lifts is taken.
    #[tokio::test]
    async fn an_event_of_a_closed_group_is_not_taken_nor_kept() {
        let store = Store::open_in_memory().await.unwrap();
        let me = Keys::generate();
        let handler = Arc::new(Groups::default());
        let dispatcher = Arc::new(Dispatcher::new().with_group(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let event = |group: &str| {
            EventBuilder::new(Kind::from(crate::classify::KIND_GROUP_MESSAGE), "sealed")
                .tag(Tag::parse(["h", group]).unwrap())
                .finalize(&Keys::generate())
                .unwrap()
        };
        let (closed, open) = (event("closed"), event("open"));
        banned::group_replace(&store, &["closed".to_string()]).await.unwrap();

        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me.clone()), PqSlot::default(), dispatcher.clone(), ctx_of(&me), sink.clone(), None);
        tx.send(raw_of(&closed)).await.unwrap();
        tx.send(raw_of(&open)).await.unwrap();
        settled(&lp, 2).await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 1, "only the open group's");
        assert!(!events_raw::contains(&store, &raw_of(&closed).id).await.unwrap(), "not seen");
        assert!(events_raw::contains(&store, &raw_of(&open).id).await.unwrap());
        drop(lp);

        banned::group_replace(&store, &[]).await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me.clone()), PqSlot::default(), dispatcher, ctx_of(&me), sink, None);
        tx.send(raw_of(&closed)).await.unwrap();
        settled(&lp, 1).await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 2, "lifted: taken");
        assert!(events_raw::contains(&store, &raw_of(&closed).id).await.unwrap());
        drop(lp);
    }

    /// A group of a private server is heard from that server's relay
    /// alone: its event by a relay of the home set is neither handled nor
    /// kept as seen, and the same event by the server's relay is taken; a
    /// group of the home set is heard by any relay but a private server's.
    #[tokio::test]
    async fn an_event_of_a_group_is_taken_from_its_server_alone() {
        let store = Store::open_in_memory().await.unwrap();
        let me = Keys::generate();
        let handler = Arc::new(Groups::default());
        let dispatcher = Arc::new(Dispatcher::new().with_group(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let server = |url: &str, kind: &str| servers::ServerRow {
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
        servers::put(&store, &server("wss://s1.example", servers::KIND_PRIVATE)).await.unwrap();
        servers::put(&store, &server("wss://home.example", servers::KIND_HOME)).await.unwrap();
        let group = |id: &str, relay: &str| messenger_store::groups::GroupRow {
            id: id.into(),
            kind: "private".into(),
            name: "Team".into(),
            about: String::new(),
            picture: String::new(),
            relay_url: relay.into(),
            owner: "o".into(),
            membership: "joined".into(),
            my_role: None,
            members: 1,
            link_epoch: 0,
            created_at: 0,
            updated_at: 0,
            needs_update: false,
        };
        messenger_store::groups::upsert(&store, &group("on-s1", "wss://S1.example/")).await.unwrap();
        messenger_store::groups::upsert(&store, &group("at-home", "wss://home.example")).await.unwrap();
        let event = |group: &str| {
            EventBuilder::new(Kind::from(crate::classify::KIND_GROUP_MESSAGE), "sealed")
                .tag(Tag::parse(["h", group]).unwrap())
                .finalize(&Keys::generate())
                .unwrap()
        };
        let by = |event: &Event, url: &str| RawEvent { source: EventSource::Relay { url: RelayUrl::parse(url).unwrap() }, ..raw_of(event) };
        let (private, home) = (event("on-s1"), event("at-home"));

        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(me.clone()), PqSlot::default(), dispatcher, ctx_of(&me), sink, None);
        tx.send(by(&private, "wss://home.example")).await.unwrap();
        tx.send(by(&home, "wss://s1.example")).await.unwrap();
        settled(&lp, 2).await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 0, "each by the other's relay");
        assert!(!events_raw::contains(&store, &raw_of(&private).id).await.unwrap(), "not seen");
        assert!(!events_raw::contains(&store, &raw_of(&home).id).await.unwrap(), "not seen");
        tx.send(by(&private, "wss://s1.example")).await.unwrap();
        tx.send(by(&home, "wss://home.example")).await.unwrap();
        tx.send(by(&event("at-home"), "wss://unknown.example")).await.unwrap();
        settled(&lp, 5).await;
        assert_eq!(handler.0.load(Ordering::SeqCst), 3, "each by its own server; home by a relay of no server");
        assert!(events_raw::contains(&store, &raw_of(&private).id).await.unwrap());
        drop(lp);
    }

    /// A DM handler that fails its first `fail` calls, then takes them.
    struct Flaky {
        calls: std::sync::atomic::AtomicUsize,
        fail: usize,
    }

    #[async_trait]
    impl messenger_core::Handler<messenger_core::DmInbound> for Flaky {
        async fn handle(&self, _: messenger_core::DmInbound, _: &Context) -> Result<Vec<messenger_core::Effect>> {
            if self.calls.fetch_add(1, Ordering::SeqCst) < self.fail {
                return Err(messenger_core::MessengerError::Storage("busy".into()));
            }
            Ok(vec![])
        }
    }

    fn ctx_of(k: &Keys) -> Context {
        Context {
            my_pubkey: PubKey::parse(&k.public_key().to_hex()).unwrap(),
            session_started_at: Timestamp(0),
            clock: Arc::new(SystemClock),
        }
    }

    /// A clock that stands where the test puts it, from where the wall
    /// clock stood when the test began. The table of the waiting wraps
    /// weighs them by the UTC day they came, so a test of its bounds must
    /// not see midnight pass unless it moves the clock itself.
    struct Hands(std::sync::atomic::AtomicI64);
    impl Hands {
        fn at_start() -> Arc<Self> {
            Arc::new(Hands(std::sync::atomic::AtomicI64::new(messenger_core::traits::Clock::now(&SystemClock).secs())))
        }
        fn forward(&self, secs: i64) {
            self.0.fetch_add(secs, Ordering::SeqCst);
        }
    }
    impl messenger_core::traits::Clock for Hands {
        fn now(&self) -> Timestamp {
            Timestamp(self.0.load(Ordering::SeqCst))
        }
    }

    /// As [`ctx_of`], on the clock `hands`.
    fn ctx_on(k: &Keys, hands: Arc<Hands>) -> Context {
        Context { clock: hands, ..ctx_of(k) }
    }

    #[tokio::test]
    async fn a_gift_wrap_that_came_while_locked_is_read_after_unlock() {
        let store = Store::open_in_memory().await.unwrap();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let handler = Arc::new(Flaky { calls: Default::default(), fail: 0 });
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), "x").finalize(&alice).unwrap();

        // Locked: nothing opens the wrap, and nothing marks it seen.
        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), None, PqSlot::default(), dispatcher.clone(), ctx_of(&bob), sink.clone(), None);
        tx.send(raw_of(&wrap)).await.unwrap();
        settled(&lp, 1).await;
        assert_eq!(lp.stats.snapshot().4, 1, "ignored without a signer");
        assert_eq!(events_raw::count(&store).await.unwrap(), 0, "not seen");
        drop(lp);

        // Unlocked: the loop is restarted and the next copy is read, once.
        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), PqSlot::default(), dispatcher, ctx_of(&bob), sink, None);
        tx.send(raw_of(&wrap)).await.unwrap();
        tx.send(raw_of(&wrap)).await.unwrap();
        settled(&lp, 2).await;
        let (received, dups, _, dm, _) = lp.stats.snapshot();
        assert_eq!((received, dups, dm), (2, 1, 1));
        assert_eq!(handler.calls.load(Ordering::SeqCst), 1);
        assert_eq!(events_raw::count(&store).await.unwrap(), 1);
        drop(lp);
    }

    /// A wrap of a private chat on a server this device does not have (one
    /// just removed, its copy late) is neither handled nor kept as seen,
    /// so the history of the server put in again brings it; so is a wrap
    /// without `srv` by the relay of a removed server.
    #[tokio::test]
    async fn a_wrap_of_a_server_not_here_is_not_taken_nor_kept() {
        let store = Store::open_in_memory().await.unwrap();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let handler = Arc::new(Flaky { calls: Default::default(), fail: 0 });
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let row = servers::ServerRow {
            id: String::new(),
            kind: servers::KIND_PRIVATE.into(),
            name: None,
            relay_url: "wss://s1.example".into(),
            relay_key: None,
            media_url: None,
            call_node: None,
            push_mode: servers::PUSH_OFF.into(),
            source: None,
            added_at: 0,
            access: "open".into(),
        };
        let s1 = servers::put_private(&store, &row).await.unwrap();
        let srv = Tag::parse([messenger_core::envelope::TAG_SERVER, s1.as_str()]).unwrap();
        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), "kept on s1").rumor_extra_tags([srv]).finalize(&alice).unwrap();
        let bare = PrivateDirectMessageBuilder::new(bob.public_key(), "by s1").finalize(&alice).unwrap();
        let by_s1 = |event: &Event| RawEvent { source: EventSource::Relay { url: RelayUrl::parse("wss://s1.example").unwrap() }, ..raw_of(event) };
        servers::remove_by_me(&store, &s1, 10).await.unwrap().unwrap();

        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), PqSlot::default(), dispatcher, ctx_of(&bob), sink, None);
        tx.send(raw_of(&wrap)).await.unwrap();
        tx.send(by_s1(&bare)).await.unwrap();
        settled(&lp, 2).await;
        assert_eq!(handler.calls.load(Ordering::SeqCst), 0, "no chat to file them under");
        assert_eq!(events_raw::count(&store).await.unwrap(), 0, "not seen");

        assert_eq!(servers::put_private(&store, &row).await.unwrap(), s1);
        tx.send(by_s1(&wrap)).await.unwrap();
        tx.send(by_s1(&bare)).await.unwrap();
        settled(&lp, 4).await;
        assert_eq!(handler.calls.load(Ordering::SeqCst), 2, "put in again: taken");
        assert_eq!(events_raw::count(&store).await.unwrap(), 2);
        drop(lp);
    }

    #[tokio::test]
    async fn an_event_whose_handler_failed_is_taken_again() {
        let store = Store::open_in_memory().await.unwrap();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let handler = Arc::new(Flaky { calls: Default::default(), fail: 1 });
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let (tx, rx) = mpsc::channel(8);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), PqSlot::default(), dispatcher, ctx_of(&bob), sink.clone(), None);

        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), "x").finalize(&alice).unwrap();
        tx.send(raw_of(&wrap)).await.unwrap(); // fails
        tx.send(raw_of(&wrap)).await.unwrap(); // taken
        tx.send(raw_of(&wrap)).await.unwrap(); // a duplicate now
        settled(&lp, 3).await;

        assert_eq!(handler.calls.load(Ordering::SeqCst), 2);
        assert_eq!(lp.stats.snapshot().1, 1, "one duplicate");
        assert_eq!(events_raw::count(&store).await.unwrap(), 1);
        assert!(sink.0.lock().unwrap().iter().any(|e| e.name == "error"), "the failure is still reported");
        drop(lp);
    }

    /// The replay of the archive hears why a handler failed: a store that
    /// could not run is `Storage`, not a bare failure, by either way in;
    /// the event stays unseen and the next try takes it.
    #[tokio::test]
    async fn the_checked_way_in_tells_the_class_of_a_failure() {
        let store = Store::open_in_memory().await.unwrap();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let handler = Arc::new(Flaky { calls: Default::default(), fail: 2 });
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let sink = Arc::new(Sink(Mutex::new(vec![])));
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), PqSlot::default(), dispatcher, ctx_of(&bob), sink, None);
        let ingress = lp.ingress();

        let wrap = PrivateDirectMessageBuilder::new(bob.public_key(), "x").finalize(&alice).unwrap();
        let err = ingress.process_checked(raw_of(&wrap)).await.unwrap_err();
        assert!(matches!(err, messenger_core::MessengerError::Storage(_)), "{err:?}");
        assert!(!events_raw::contains(&store, &raw_of(&wrap).id).await.unwrap(), "not seen");

        let opened = crate::classify::classify(&raw_of(&wrap), Some(&bob), None);
        let Inbound::Dm(mut opened) = opened else { panic!("a dm") };
        opened.envelope.source = EventSource::Archive;
        let err = ingress.process_opened_checked(opened.clone()).await.unwrap_err();
        assert!(matches!(err, messenger_core::MessengerError::Storage(_)), "{err:?}");

        assert_eq!(ingress.process_opened_checked(opened.clone()).await.unwrap(), Processed::Applied);
        assert_eq!(ingress.process_opened(opened).await, Processed::Duplicate, "the old way in answers as before");
        drop(lp);
    }

    // ─── Hybrid wraps that wait (`msg_pq_pending`) ──────────────────────────

    fn kem_of(byte: u8) -> messenger_giftwrap::KemSecret {
        veydan_pq::AccountSecret::from_bytes([byte; 32]).kem()
    }

    fn held(byte: u8, generation: u32) -> Option<messenger_giftwrap::Held> {
        Some(messenger_giftwrap::Held::new(kem_of(byte), generation))
    }

    /// A message of `from` to `to` under the hybrid seal to `kem`.
    fn hybrid(from: &Keys, to: &Keys, kem: &messenger_giftwrap::KemSecret, text: &str, tags: Vec<Tag>) -> Event {
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, text).tag(Tag::public_key(to.public_key())).finalize_unsigned(from.public_key());
        rumor.ensure_id();
        messenger_giftwrap::gift_wrap(from, &to.public_key(), Some(kem.public_key()), rumor, tags).unwrap()
    }

    /// A DM handler that keeps what reached it: the text and where it came
    /// from. As the real one, it says of a message of a wrap that waited
    /// that it landed as not read.
    #[derive(Default)]
    struct Heard(Mutex<Vec<(String, EventSource)>>);

    #[async_trait]
    impl messenger_core::Handler<messenger_core::DmInbound> for Heard {
        async fn handle(&self, dm: messenger_core::DmInbound, _: &Context) -> Result<Vec<messenger_core::Effect>> {
            self.0.lock().unwrap().push((dm.content, dm.envelope.source));
            if messenger_core::inbound::waited() {
                messenger_core::inbound::waited_landed();
            }
            Ok(vec![])
        }
    }

    impl Heard {
        fn texts(&self) -> Vec<String> {
            self.0.lock().unwrap().iter().map(|(t, _)| t.clone()).collect()
        }
    }

    /// The archive, counting what it was told.
    #[derive(Default)]
    struct Told(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl KeptSink for Told {
        async fn kept(&self, _: &RawEvent, _: Kept, _: Timestamp) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct At(std::sync::atomic::AtomicI64);

    impl messenger_core::Clock for At {
        fn now(&self) -> Timestamp {
            Timestamp(self.0.load(Ordering::SeqCst))
        }
    }

    /// A device without the secret keeps the hybrid wraps to it, each
    /// once; with a secret that is not theirs it tries each once and keeps
    /// them; with theirs they go through the steps in the order they came,
    /// as history, are kept as seen and told to the archive, once.
    #[tokio::test]
    async fn a_hybrid_wrap_waits_for_the_secret_and_goes_through_once_in_the_order_it_came() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let told = Arc::new(Told::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let kept: Arc<dyn KeptSink> = told.clone();
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), Some(kept));
        let ingress = lp.ingress();

        let waiting: Vec<Event> = ["one", "two", "three"].iter().map(|t| hybrid(&alice, &bob, &kem, t, vec![])).collect();
        let plain = PrivateDirectMessageBuilder::new(bob.public_key(), "plain").finalize(&alice).unwrap();
        assert_eq!(ingress.process(raw_of(&waiting[0])).await, Processed::Sealed);
        assert_eq!(ingress.process(raw_of(&plain)).await, Processed::Applied, "a NIP-44 wrap is read as ever");
        assert_eq!(ingress.process(raw_of(&waiting[1])).await, Processed::Sealed);
        assert_eq!(ingress.process(raw_of(&waiting[2])).await, Processed::Sealed);
        // A relay brings one again: still one row, still not seen.
        assert_eq!(ingress.process(raw_of(&waiting[0])).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 3);
        assert_eq!(events_raw::count(&store).await.unwrap(), 1, "only the one that opened is seen");
        assert_eq!(handler.texts(), vec!["plain"]);
        assert_eq!(told.0.load(Ordering::SeqCst), 1);

        // No key: nothing to try with.
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        // The secret of another generation: each is tried once and stays.
        slot.set(held(2, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 3, done: 0, failed: 0, landed: 0 });
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default(), "not twice with the key that did not open them");
        assert_eq!(ingress.process(raw_of(&waiting[1])).await, Processed::Sealed, "nor when a relay brings one again");
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 3);

        // The secret they were sealed to.
        slot.set(held(1, 2));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 3, done: 3, failed: 0, landed: 3 });
        assert_eq!(handler.texts(), vec!["plain", "one", "two", "three"], "in the order they came");
        let heard = handler.0.lock().unwrap().clone();
        assert!(heard[1..].iter().all(|(_, source)| matches!(source, EventSource::Sync { .. })), "as history: {heard:?}");
        assert!(matches!(heard[0].1, EventSource::Relay { .. }));
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0);
        assert_eq!(events_raw::count(&store).await.unwrap(), 4);
        assert_eq!(told.0.load(Ordering::SeqCst), 4, "the archive hears of each");
        // Nothing comes twice: neither by another try nor by a relay.
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        assert_eq!(ingress.process(raw_of(&waiting[2])).await, Processed::Duplicate);
        assert_eq!(handler.texts().len(), 4);
        // With the key in its slot a hybrid wrap is read as it comes, live.
        let live = hybrid(&alice, &bob, &kem, "live", vec![]);
        assert_eq!(ingress.process(raw_of(&live)).await, Processed::Applied);
        assert!(matches!(handler.0.lock().unwrap().last().unwrap().1, EventSource::Relay { .. }));
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0);
        drop(lp);
    }

    /// Decision D21, row 84 of internal/pq-plan.md: a wrap a key of
    /// before opened is counted when it is marked seen — how many, when,
    /// from whom — once per wrap, whether it came live or waited for the
    /// secret; one the key of now opened, a NIP-44 one, a copy brought
    /// again count nothing.
    #[tokio::test]
    async fn a_wrap_a_key_of_before_opened_is_counted_once_it_is_seen() {
        use crate::earlier::{read, OpenedEarlier};
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        // Sealed to the first key while this device held none: it waits.
        let waited = hybrid(&carol, &bob, &kem_of(1), "waited", vec![]);
        assert_eq!(ingress.process(raw_of(&waited)).await, Processed::Sealed);

        // The first key was replaced a while ago: what is dated after it counts.
        slot.set(Some(messenger_giftwrap::Held::with_earlier_at(kem_of(2), 2, vec![(kem_of(1), 1, Some(1_000))])));
        let plain = PrivateDirectMessageBuilder::new(bob.public_key(), "plain").finalize(&alice).unwrap();
        assert_eq!(ingress.process(raw_of(&plain)).await, Processed::Applied);
        assert_eq!(ingress.process(raw_of(&hybrid(&alice, &bob, &kem_of(2), "now", vec![]))).await, Processed::Applied);
        assert_eq!(read(&store).await.unwrap(), None, "nothing opened by a key of before");

        let before = hybrid(&alice, &bob, &kem_of(1), "before", vec![]);
        assert_eq!(ingress.process(raw_of(&before)).await, Processed::Applied);
        let first = read(&store).await.unwrap().unwrap();
        assert_eq!((first.count, first.last_sender.as_str()), (1, alice.public_key().to_hex().as_str()));
        assert!(first.last_at > 0);
        assert_eq!(ingress.process(raw_of(&before)).await, Processed::Duplicate);
        assert_eq!(read(&store).await.unwrap().unwrap().count, 1, "a copy brought again is not counted");

        // The one that waited opens now, by the key of before.
        assert_eq!(ingress.retry_sealed().await.unwrap().done, 1);
        let now = read(&store).await.unwrap().unwrap();
        assert_eq!(now, OpenedEarlier { count: 2, last_at: now.last_at, last_sender: carol.public_key().to_hex() });
        assert_eq!(handler.texts(), vec!["plain", "now", "before", "waited"]);
        drop(lp);
    }

    /// The review of task 5б, row 84: a wrap sealed to a key before it was
    /// replaced and fetched late is no sign of anything; only one whose
    /// rumor is dated after the replacement is counted, and none when the
    /// time of the replacement is not known.
    #[tokio::test]
    async fn a_wrap_sealed_before_its_key_was_replaced_is_not_counted() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(Arc::new(Heard::default())));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        slot.set(Some(messenger_giftwrap::Held::with_earlier_at(kem_of(2), 2, vec![(kem_of(1), 1, Some(2_000_000))])));
        let dated = |text: &str, at: u64| {
            let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, text)
                .tag(Tag::public_key(bob.public_key()))
                .custom_created_at(nostr::prelude::Timestamp::from_secs(at))
                .finalize_unsigned(alice.public_key());
            rumor.ensure_id();
            messenger_giftwrap::gift_wrap(&alice, &bob.public_key(), Some(kem_of(1).public_key()), rumor, vec![]).unwrap()
        };
        assert_eq!(ingress.process(raw_of(&dated("long ago", 1_000_000))).await, Processed::Applied);
        assert_eq!(crate::earlier::read(&store).await.unwrap(), None, "sealed long before the key was replaced");
        assert_eq!(ingress.process(raw_of(&dated("after", 2_000_001))).await, Processed::Applied);
        assert_eq!(crate::earlier::read(&store).await.unwrap().map(|o| o.count), Some(1), "sealed after it was replaced");

        slot.set(Some(messenger_giftwrap::Held::with_earlier(kem_of(2), 2, vec![(kem_of(1), 1)])));
        assert_eq!(ingress.process(raw_of(&dated("unknown", 2_000_002))).await, Processed::Applied);
        assert_eq!(crate::earlier::read(&store).await.unwrap().map(|o| o.count), Some(1), "the time of the replacement not known");
        drop(lp);
    }

    /// A wrap whose handling failed when it was tried again stays as it
    /// was, not marked with the keys, and the call says so: the caller
    /// comes again, and it opens then.
    #[tokio::test]
    async fn a_waiting_wrap_whose_handling_failed_stays_untried_and_the_call_says_so() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Flaky { calls: Default::default(), fail: 1 });
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        let wrap = hybrid(&alice, &bob, &kem, "late", vec![]);
        assert_eq!(ingress.process(raw_of(&wrap)).await, Processed::Sealed);

        slot.set(held(1, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 1, done: 0, failed: 1, landed: 0 });
        let waits = pq_pending::waits(&store, &raw_of(&wrap).id).await.unwrap().unwrap();
        assert_eq!(waits.tried, None, "not marked as tried: it was not");
        assert_eq!(pq_pending::count(&store, slot.tag().as_deref()).await.unwrap(), 1, "still among what may open");
        assert!(!events_raw::contains(&store, &raw_of(&wrap).id).await.unwrap());
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 1, done: 1, failed: 0, landed: 0 });
        assert_eq!(handler.calls.load(Ordering::SeqCst), 2);
        assert!(pq_pending::waits(&store, &raw_of(&wrap).id).await.unwrap().is_none());
        drop(lp);
    }

    /// A wrap kept to wait whose message came another way (the archive
    /// brought it opened) waits no more, whichever way finds it out: the
    /// replay itself, a relay that brings the wrap again, the next try.
    /// One these keys did not open stays in the table and out of the count.
    #[tokio::test]
    async fn a_waiting_wrap_seen_another_way_leaves_the_table() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        let opened_of = |wrap: &Event, text: &str| DmInbound {
            envelope: messenger_core::inbound::Envelope {
                wire_id: raw_of(wrap).id,
                source: EventSource::Archive,
                wire_created_at: Timestamp(wrap.created_at.as_secs() as i64),
            },
            rumor_id: messenger_core::EventId::parse(&"2".repeat(64)).unwrap(),
            sender: PubKey::parse(&alice.public_key().to_hex()).unwrap(),
            recipients: vec![],
            created_at: Timestamp(5),
            content: text.into(),
            reply_to: None,
            rumor_kind: 14,
            srv: None,
            hybrid: false,
        };

        // The replay finds the wrap waiting.
        let first = hybrid(&alice, &bob, &kem, "first", vec![]);
        assert_eq!(ingress.process(raw_of(&first)).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1);
        assert_eq!(ingress.process_opened(opened_of(&first, "first")).await, Processed::Applied);
        assert!(pq_pending::waits(&store, &raw_of(&first).id).await.unwrap().is_none(), "its message is here");
        assert_eq!(ingress.process(raw_of(&first)).await, Processed::Duplicate);

        // A row an earlier build left beside the row of seen: a relay
        // that brings the wrap again, or the next try, clears it.
        let now = messenger_core::Clock::now(&SystemClock).secs();
        pq_pending::put(&store, &raw_of(&first), None, None, now).await.unwrap();
        assert_eq!(ingress.process(raw_of(&first)).await, Processed::Duplicate);
        assert!(pq_pending::waits(&store, &raw_of(&first).id).await.unwrap().is_none());
        pq_pending::put(&store, &raw_of(&first), None, None, now).await.unwrap();
        assert_eq!(ingress.process_opened(opened_of(&first, "first")).await, Processed::Duplicate);
        assert!(pq_pending::waits(&store, &raw_of(&first).id).await.unwrap().is_none());
        pq_pending::put(&store, &raw_of(&first), None, None, now).await.unwrap();
        slot.set(held(1, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 1, done: 1, failed: 0, landed: 0 });
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0);
        assert_eq!(handler.texts(), vec!["first"], "handled once");

        // What these keys do not open stays, so that a relay bringing it
        // again costs nothing, and is not counted among what may open.
        let junk = hybrid(&alice, &bob, &kem_of(9), "junk", vec![]);
        assert_eq!(ingress.process(raw_of(&junk)).await, Processed::Sealed);
        let tag = slot.tag();
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1);
        assert_eq!(pq_pending::count(&store, tag.as_deref()).await.unwrap(), 0);
        // A row that does not read as an event goes at the next try.
        let mut bent = raw_of(&hybrid(&alice, &bob, &kem, "bent", vec![]));
        bent.json = serde_json::json!({ "id": bent.id.as_hex(), "kind": KIND_GIFT_WRAP });
        pq_pending::put(&store, &bent, None, None, now).await.unwrap();
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 2);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1);
        drop(lp);
    }

    /// The keys come while wraps are on their way through without them:
    /// whatever the order, none is left kept and untried once the try of
    /// the waiting ones returned and the rest went through.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wrap_kept_while_the_keys_came_is_not_missed_by_the_try() {
        for round in 0..8u8 {
            let store = Store::open_in_memory().await.unwrap();
            let (alice, bob) = (Keys::generate(), Keys::generate());
            let kem = kem_of(1);
            let handler = Arc::new(Heard::default());
            let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
            let slot = PqSlot::default();
            let (_tx, rx) = mpsc::channel(1);
            let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
            let ingress = lp.ingress();
            let wraps: Vec<Event> = (0..24).map(|n| hybrid(&alice, &bob, &kem, &format!("m{n}"), vec![])).collect();
            let feeding: Vec<_> = wraps
                .iter()
                .map(|w| {
                    let (ingress, raw) = (ingress.clone(), raw_of(w));
                    tokio::spawn(async move { ingress.process(raw).await })
                })
                .collect();
            for _ in 0..round {
                tokio::task::yield_now().await;
            }
            slot.set(held(1, 1));
            let retried = ingress.retry_sealed().await.unwrap();
            assert_eq!(retried.failed, 0);
            for task in feeding {
                assert_ne!(task.await.unwrap(), Processed::Failed);
            }
            let tag = slot.tag().unwrap();
            let left = pq_pending::untried(&store, &tag, 0, 100).await.unwrap();
            assert!(left.is_empty(), "round {round}: {} kept and never tried with the keys", left.len());
            assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0, "round {round}");
            assert_eq!(handler.texts().len(), wraps.len(), "round {round}");
            drop(lp);
        }
    }

    /// The rows a build from before the hybrid wrap left: it kept the id
    /// of every wrap it could not read. The pass moves the hybrid ones to
    /// me back to wait, once, and leaves the rest; with the key they open.
    #[tokio::test]
    async fn what_an_earlier_build_marked_as_seen_comes_back_to_wait_once() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();

        // As the old code wrote them: `insert_if_new` of the event as it came.
        let unread: Vec<Event> = ["one", "two", "three"].iter().map(|t| hybrid(&alice, &bob, &kem, t, vec![])).collect();
        let classic = PrivateDirectMessageBuilder::new(bob.public_key(), "classic").finalize(&alice).unwrap();
        let to_carol = hybrid(&alice, &carol, &kem, "not mine", vec![]);
        let past = Tag::expiration(nostr::types::Timestamp::from_secs(1_000));
        let expired = hybrid(&alice, &bob, &kem, "expired", vec![past]);
        let profile = EventBuilder::new(Kind::Metadata, "{}").finalize(&alice).unwrap();
        for e in unread.iter().chain([&classic, &to_carol, &expired, &profile]) {
            assert!(events_raw::insert_if_new(&store, &raw_of(e)).await.unwrap());
        }
        // The stand-in of a message the archive brought: no wrap in it.
        let stub = stub_of_opened(&DmInbound {
            envelope: messenger_core::inbound::Envelope {
                wire_id: EventId::parse(&"7".repeat(64)).unwrap(),
                source: EventSource::Archive,
                wire_created_at: Timestamp(7),
            },
            rumor_id: EventId::parse(&"2".repeat(64)).unwrap(),
            sender: PubKey::parse(&alice.public_key().to_hex()).unwrap(),
            recipients: vec![],
            created_at: Timestamp(5),
            content: "x".into(),
            reply_to: None,
            rumor_kind: 14,
            srv: None,
            hybrid: false,
        });
        assert!(events_raw::insert_if_new(&store, &stub).await.unwrap());
        assert_eq!(events_raw::count(&store).await.unwrap(), 8);
        // A relay would not bring them again, and nothing tries them.
        assert_eq!(ingress.process(raw_of(&unread[0])).await, Processed::Duplicate);

        assert_eq!(ingress.reclaim_seen().await.unwrap(), 3);
        assert_eq!(settings::get(&store, KEY_SEEN_SWEEP).await.unwrap().as_deref(), Some("done"));
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 3);
        for e in &unread {
            assert_eq!(pq_pending::waits(&store, &raw_of(e).id).await.unwrap().map(|w| (w.tried, w.kept, w.mine)), Some((None, true, false)));
            assert!(!events_raw::contains(&store, &raw_of(e).id).await.unwrap());
        }
        for e in [&classic, &to_carol, &expired, &profile] {
            assert!(events_raw::contains(&store, &raw_of(e).id).await.unwrap(), "left as it was");
        }
        assert!(events_raw::contains(&store, &stub.id).await.unwrap());
        // Once: a wrap seen after the pass is not taken back by another.
        assert!(events_raw::insert_if_new(&store, &raw_of(&hybrid(&alice, &bob, &kem, "later", vec![]))).await.unwrap());
        assert_eq!(ingress.reclaim_seen().await.unwrap(), 0);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 3);

        // With the key they open, in the order they came, and are seen.
        slot.set(held(1, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 3, done: 3, failed: 0, landed: 3 });
        assert_eq!(handler.texts(), vec!["one", "two", "three"]);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0);
        assert!(events_raw::contains(&store, &raw_of(&unread[2]).id).await.unwrap());
        drop(lp);
    }

    /// A note of the channels of communities under the hybrid seal, as
    /// its builder marks it outside: rumor 30079, `["channel", "1"]`.
    fn channels_note(from: &Keys, to: &Keys, kem: &messenger_giftwrap::KemSecret, text: &str) -> Event {
        let mut rumor = EventBuilder::new(Kind::Custom(30079), text).tag(Tag::public_key(to.public_key())).finalize_unsigned(from.public_key());
        rumor.ensure_id();
        messenger_giftwrap::gift_wrap(from, &to.public_key(), Some(kem.public_key()), rumor, vec![Tag::parse([CHANNELS_MARK, "1"]).unwrap()]).unwrap()
    }

    /// A hybrid note of the channels that does not open here is theirs to
    /// keep (`cm_sealed_wraps`): the messenger neither keeps nor counts
    /// it, without a secret or with one that is not its, and passes it by
    /// as seen. One an earlier build kept leaves the table when a relay
    /// brings it again, and the one-time pass over what was seen leaves
    /// such a wrap where it is. A message beside it waits as ever.
    #[tokio::test]
    async fn a_note_of_the_channels_sealed_to_a_key_not_held_is_neither_kept_nor_counted() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        let count = || pq_pending::count(&store, None);

        // No secret on the device.
        let note = channels_note(&alice, &bob, &kem, "a join");
        let message = hybrid(&alice, &bob, &kem, "a message", vec![]);
        assert_eq!(ingress.process(raw_of(&note)).await, Processed::Ignored);
        assert_eq!(ingress.process(raw_of(&message)).await, Processed::Sealed);
        assert_eq!(count().await.unwrap(), 1, "the message alone waits");
        assert!(pq_pending::waits(&store, &raw_of(&note).id).await.unwrap().is_none());
        assert!(events_raw::contains(&store, &raw_of(&note).id).await.unwrap(), "seen, as a note that opened is");
        assert!(!events_raw::contains(&store, &raw_of(&message).id).await.unwrap());
        assert_eq!(ingress.process(raw_of(&note)).await, Processed::Duplicate);

        // A secret that is not the one it is sealed to.
        slot.set(held(2, 1));
        let second = channels_note(&alice, &bob, &kem, "an invite");
        assert_eq!(ingress.process(raw_of(&second)).await, Processed::Ignored);
        assert_eq!(count().await.unwrap(), 1);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 1, done: 0, failed: 0, landed: 0 }, "the message, and nothing of the channels");

        // What an earlier build kept leaves when a relay brings it again,
        // whether it was tried with these keys or not.
        let old: Vec<Event> = ["kept untried", "kept and tried"].iter().map(|t| channels_note(&alice, &bob, &kem, t)).collect();
        let now = messenger_core::Clock::now(&SystemClock).secs();
        pq_pending::put(&store, &raw_of(&old[0]), None, None, now).await.unwrap();
        pq_pending::put(&store, &raw_of(&old[1]), None, slot.tag().as_deref(), now).await.unwrap();
        assert_eq!(count().await.unwrap(), 3);
        for e in &old {
            assert_eq!(ingress.process(raw_of(e)).await, Processed::Ignored);
            assert!(events_raw::contains(&store, &raw_of(e).id).await.unwrap());
        }
        assert_eq!(count().await.unwrap(), 1);

        // The pass over what an earlier build marked as seen takes the
        // message back to wait and leaves the note of the channels.
        let (seen_note, seen_message) = (channels_note(&alice, &bob, &kem, "seen"), hybrid(&alice, &bob, &kem, "seen message", vec![]));
        for e in [&seen_note, &seen_message] {
            assert!(events_raw::insert_if_new(&store, &raw_of(e)).await.unwrap());
        }
        assert_eq!(ingress.reclaim_seen().await.unwrap(), 1);
        assert_eq!(count().await.unwrap(), 2);
        assert!(events_raw::contains(&store, &raw_of(&seen_note).id).await.unwrap());
        assert!(pq_pending::waits(&store, &raw_of(&seen_note).id).await.unwrap().is_none());
        assert!(pq_pending::waits(&store, &raw_of(&seen_message).id).await.unwrap().is_some());

        // With the secret the messages open, and nothing of the channels
        // comes with them.
        slot.set(held(1, 2));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 2, done: 2, failed: 0, landed: 2 });
        assert_eq!(handler.texts(), vec!["a message", "seen message"]);
        assert_eq!(count().await.unwrap(), 0);
        drop(lp);
    }

    /// The pass goes on from the row it reached, and what it moves is held
    /// to the bounds of the table: the newest stay (all of one day here).
    #[tokio::test]
    async fn the_pass_goes_on_from_where_it_was_cut_and_keeps_the_newest() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let dispatcher = Arc::new(Dispatcher::new().with_dm(Arc::new(Heard::default())));
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), PqSlot::default(), dispatcher, ctx_on(&bob, Hands::at_start()), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        // One wrap, kept under many ids: the pass reads what the row says.
        let wrap = raw_of(&hybrid(&alice, &bob, &kem, "x", vec![]));
        let total = pq_pending::MAX_ROWS + 450;
        let id_of = |n: i64| EventId::parse(&format!("{n:064x}")).unwrap();
        for n in 0..total {
            let mut raw = wrap.clone();
            raw.id = id_of(n);
            raw.json["id"] = serde_json::json!(raw.id.as_hex());
            assert!(events_raw::insert_if_new(&store, &raw).await.unwrap());
        }
        // Cut short after the first rows: as a pass that stopped there.
        settings::set(&store, KEY_SEEN_SWEEP, "300").await.unwrap();
        assert_eq!(ingress.reclaim_seen().await.unwrap(), (total - 300) as u64);
        assert_eq!(events_raw::count(&store).await.unwrap(), 300, "the rows before the mark are not read again");
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), pq_pending::MAX_ROWS, "never more than the bound");
        assert!(pq_pending::waits(&store, &id_of(300)).await.unwrap().is_none(), "the oldest went");
        assert!(pq_pending::waits(&store, &id_of(total - 1)).await.unwrap().is_some(), "the newest stay");
        assert_eq!(settings::get(&store, KEY_SEEN_SWEEP).await.unwrap().as_deref(), Some("done"));
        drop(lp);
    }

    /// Decision D21 of internal/pq-plan.md: a wrap sealed to the key of an
    /// earlier generation, still on its way when the secret changed, opens
    /// with the key the device kept of it — as it comes, and from among
    /// those that wait; what none of its keys opens is marked as tried
    /// with all of them.
    #[tokio::test]
    async fn a_wrap_sealed_to_an_earlier_generation_opens_with_the_key_the_device_kept_of_it() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();
        let both = || Some(messenger_giftwrap::Held::with_earlier(kem_of(2), 2, vec![(kem_of(1), 1)]));

        // The secret was replaced: generation 2, the one before it kept.
        slot.set(both());
        let in_flight = hybrid(&alice, &bob, &kem_of(1), "sealed to the first", vec![]);
        assert_eq!(ingress.process(raw_of(&in_flight)).await, Processed::Applied);
        assert_eq!(ingress.process(raw_of(&hybrid(&alice, &bob, &kem_of(2), "sealed to the second", vec![]))).await, Processed::Applied);
        assert!(matches!(handler.0.lock().unwrap()[0].1, EventSource::Relay { .. }), "as it came, live");
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0);

        // A device that holds the second alone (confirmed by another one,
        // it never held the first): the wrap waits, tried with what it has.
        slot.set(held(2, 2));
        let waits = hybrid(&alice, &bob, &kem_of(1), "waited for the first", vec![]);
        let never = hybrid(&alice, &bob, &kem_of(9), "to a key nobody here held", vec![]);
        assert_eq!(ingress.process(raw_of(&waits)).await, Processed::Sealed);
        assert_eq!(ingress.process(raw_of(&never)).await, Processed::Sealed);
        assert_eq!(pq_pending::waits(&store, &raw_of(&waits).id).await.unwrap().unwrap().tried, slot.tag());
        assert_eq!(ingress.retry_sealed().await.unwrap().tried, 0, "not twice with the same keys");

        // With the earlier key among those held the set has another name:
        // both are tried, one opens, the other is marked with the whole set.
        slot.set(both());
        let done = ingress.retry_sealed().await.unwrap();
        assert_eq!((done.tried, done.done), (2, 1));
        assert_eq!(handler.texts(), vec!["sealed to the first", "sealed to the second", "waited for the first"]);
        let tag = slot.tag().unwrap();
        assert!(tag.contains('+'), "{tag}");
        assert_eq!(pq_pending::waits(&store, &raw_of(&never).id).await.unwrap().unwrap().tried, Some(tag));
        assert_eq!(ingress.retry_sealed().await.unwrap().tried, 0);
        drop(lp);
    }

    /// What is not a wrap to me never waits; junk framed as hybrid and
    /// addressed to me does, once per key, within the bounds of the table;
    /// a wrap past its own expiration does not.
    #[tokio::test]
    async fn junk_and_what_is_for_another_account_do_not_wait_for_ever() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob, carol) = (Keys::generate(), Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let clock = Arc::new(At(std::sync::atomic::AtomicI64::new(1_800_000_000)));
        let ctx = Context { my_pubkey: PubKey::parse(&bob.public_key().to_hex()).unwrap(), session_started_at: Timestamp(0), clock: clock.clone() };
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx, Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();

        // A hybrid wrap to carol that a relay handed to bob.
        let to_carol = hybrid(&alice, &carol, &kem_of(3), "not bob's", vec![]);
        assert_eq!(ingress.process(raw_of(&to_carol)).await, Processed::Ignored);
        // A wrap whose signature does not hold.
        let real = hybrid(&alice, &bob, &kem, "real", vec![]);
        let other = hybrid(&alice, &bob, &kem, "another", vec![]);
        let mut forged = serde_json::to_value(&other).unwrap();
        // The last character changed for one it is not, so the content
        // differs whatever it ended with.
        let last = if other.content.ends_with('A') { 'B' } else { 'A' };
        forged["content"] = serde_json::Value::String(format!("{}{last}", &other.content[..other.content.len() - 1]));
        let forged: Event = serde_json::from_value(forged).unwrap();
        assert_eq!(ingress.process(raw_of(&forged)).await, Processed::Ignored);
        // A hybrid wrap whose expiration (NIP-40) passed before it came.
        let late = hybrid(&alice, &bob, &kem, "late", vec![Tag::expiration(nostr::types::Timestamp::from_secs(1_799_999_999))]);
        assert_eq!(ingress.process(raw_of(&late)).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0, "none of them waits");

        // Junk to bob, framed as hybrid and signed by whoever made it:
        // not told from a wrap to a key bob does not hold, so it waits.
        let junk = |n: u64| -> Event {
            EventBuilder::new(Kind::GiftWrap, format!("UAAA{}", "A".repeat(1_600)))
                .tag(Tag::public_key(bob.public_key()))
                .custom_created_at(nostr::types::Timestamp::from_secs(1_700_000_000 + n))
                .finalize(&carol)
                .unwrap()
        };
        assert!(messenger_giftwrap::is_hybrid(&junk(0).content));
        assert_eq!(ingress.process(raw_of(&junk(0))).await, Processed::Sealed);
        let soon = hybrid(&alice, &bob, &kem, "soon gone", vec![Tag::expiration(nostr::types::Timestamp::from_secs(1_800_000_600))]);
        assert_eq!(ingress.process(raw_of(&soon)).await, Processed::Sealed);
        assert_eq!(ingress.process(raw_of(&real)).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 3);

        // The secret comes after the expiration of one of them: that one
        // is not opened, the real one opens, the junk is tried once and
        // stays until its term.
        clock.0.store(1_800_000_601, Ordering::SeqCst);
        slot.set(held(1, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 2, done: 1, failed: 0, landed: 1 });
        assert_eq!(handler.texts(), vec!["real"]);
        // The one past its expiration goes a day after the sweep that
        // found it so, never on that one reading of the clock.
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 2);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        clock.0.store(1_800_000_601 + pq_pending::OVER_CONFIRM_SECS, Ordering::SeqCst);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        assert_eq!(handler.texts(), vec!["real"], "never opened");
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1);
        assert_eq!(ingress.process(raw_of(&junk(0))).await, Processed::Sealed, "a copy of it costs one read of a row");
        let over = 1_800_000_601 + pq_pending::MAX_AGE_SECS + 1;
        clock.0.store(over, Ordering::SeqCst);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1, "one reading drops nothing");
        clock.0.store(over + pq_pending::OVER_CONFIRM_SECS, Ordering::SeqCst);
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried::default());
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 0, "kept no longer than the term and a day");
        drop(lp);
    }

    /// A flood of junk past the bound of the table costs the wraps that
    /// came first on its own day: what waited from the days before stays,
    /// and nothing that comes after it is lost.
    #[tokio::test]
    async fn a_flood_of_junk_costs_the_oldest_of_its_day_and_what_waited_before_still_opens() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob, mallory) = (Keys::generate(), Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let hands = Hands::at_start();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_on(&bob, hands.clone()), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();

        let before = hybrid(&alice, &bob, &kem, "the day before", vec![]);
        assert_eq!(ingress.process(raw_of(&before)).await, Processed::Sealed);
        // A day later: one real wrap, then the flood.
        hands.forward(86_400);
        let first = hybrid(&alice, &bob, &kem, "before the flood", vec![]);
        assert_eq!(ingress.process(raw_of(&first)).await, Processed::Sealed);
        let content = format!("UAAA{}", "A".repeat(1_600));
        for n in 0..pq_pending::MAX_ROWS as u64 {
            let junk = EventBuilder::new(Kind::GiftWrap, content.as_str())
                .tag(Tag::public_key(bob.public_key()))
                .custom_created_at(nostr::types::Timestamp::from_secs(1_700_000_000 + n))
                .finalize(&mallory)
                .unwrap();
            assert_eq!(ingress.process(raw_of(&junk)).await, Processed::Sealed);
        }
        let after = hybrid(&alice, &bob, &kem, "after the flood", vec![]);
        assert_eq!(ingress.process(raw_of(&after)).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), pq_pending::MAX_ROWS, "never more than the bound");
        assert!(pq_pending::waits(&store, &raw_of(&before).id).await.unwrap().is_some(), "the day before keeps what waited");
        assert!(pq_pending::waits(&store, &raw_of(&first).id).await.unwrap().is_none(), "the oldest of the flood's day went");
        assert!(pq_pending::waits(&store, &raw_of(&after).id).await.unwrap().is_some());

        slot.set(held(1, 1));
        let done = ingress.retry_sealed().await.unwrap();
        assert_eq!((done.tried, done.done), (pq_pending::MAX_ROWS as u64, 2));
        assert_eq!(handler.texts(), vec!["the day before", "after the flood"]);
        // The wrap the flood pushed out is not lost for good: the relay
        // still has it, and its next copy opens.
        assert_eq!(ingress.process(raw_of(&first)).await, Processed::Applied);
        drop(lp);
    }

    /// A wrap this device made for its own account while it could not open
    /// it is named before the relay brings it back: it is kept when it
    /// comes, apart from what others sent, and opens with them.
    #[tokio::test]
    async fn an_own_copy_named_when_it_was_made_is_kept_apart_and_opens_with_the_rest() {
        let store = Store::open_in_memory().await.unwrap();
        let (alice, bob) = (Keys::generate(), Keys::generate());
        let kem = kem_of(1);
        let handler = Arc::new(Heard::default());
        let dispatcher = Arc::new(Dispatcher::new().with_dm(handler.clone()));
        let slot = PqSlot::default();
        let (_tx, rx) = mpsc::channel(1);
        let lp = IngressLoop::spawn(rx, store.clone(), Some(bob.clone()), slot.clone(), dispatcher, ctx_of(&bob), Arc::new(Sink(Mutex::new(vec![]))), None);
        let ingress = lp.ingress();

        // Bob's own copy of what he wrote to alice, sealed to the key of
        // his account, which this device does not hold.
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "mine").tag(Tag::public_key(alice.public_key())).finalize_unsigned(bob.public_key());
        rumor.ensure_id();
        let own = messenger_giftwrap::gift_wrap(&bob, &bob.public_key(), Some(kem.public_key()), rumor, vec![]).unwrap();
        pq_pending::put_mine(&store, &raw_of(&own).id, own.created_at.as_secs() as i64, None, messenger_core::Clock::now(&SystemClock).secs()).await.unwrap();
        let theirs = hybrid(&alice, &bob, &kem, "theirs", vec![]);
        assert_eq!(ingress.process(raw_of(&own)).await, Processed::Sealed);
        assert_eq!(ingress.process(raw_of(&theirs)).await, Processed::Sealed);
        assert_eq!(pq_pending::count(&store, None).await.unwrap(), 1, "what others sent");
        let mine = pq_pending::waits(&store, &raw_of(&own).id).await.unwrap().unwrap();
        assert!(mine.mine && mine.kept);

        slot.set(held(1, 1));
        assert_eq!(ingress.retry_sealed().await.unwrap(), Retried { tried: 2, done: 2, failed: 0, landed: 2 });
        assert_eq!(handler.texts(), vec!["mine", "theirs"]);
        assert!(pq_pending::waits(&store, &raw_of(&own).id).await.unwrap().is_none());
        drop(lp);
    }
}
