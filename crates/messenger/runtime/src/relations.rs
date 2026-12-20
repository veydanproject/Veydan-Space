// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The list first (`messenger_dm::snapshot`, internal/messenger-wire.md §3,
//! "Снимок отношений"): a session reads the snapshot of my relations from
//! my relays before it subscribes to the inbox or asks for the history,
//! so a blocked stranger's old messages meet the block and a contact added
//! quietly on my other device is a contact here from the first message.
//! Then it keeps a live subscription on the same events, so the decisions
//! of my other devices come as they are taken; and it publishes this
//! device's list three seconds after a decision, and at the start when the
//! relays are behind it. Without a relay, or in silent mode, nothing is
//! read and the session goes on without the list, which is read later.
//!
//! A read is a word on the relays only when one of them answered it
//! (EOSE): a relay that stays silent, drops the REQ or runs out of patience
//! says nothing of what it holds, and a list read as nothing from it would
//! be published over the real one. Until a relay answers, the list stays
//! unknown, nothing of it is published, and the read is made again.
//!
//! One path applies the pieces, live or fetched: the pool forwards every
//! event the relays answer, a fetch's among them, and the ingress loop
//! hands each to `RelationsHandler`. The fetch at the start is the way to
//! know that the relays have answered (EOSE) and which events make the
//! set; the start waits for the loop to have applied them, then reads the
//! set once more for what it is (the revision, whether it is whole), which
//! changes nothing twice.

use crate::private::{Listening, UI_EVENT_SERVERS_UPDATED};
use crate::session::history_catch_up;
use crate::RelayService;
use async_trait::async_trait;
use messenger_core::traits::{RelayState, SystemClock, UiEvent};
use messenger_core::{Clock, Context, Effect, Handler, MessengerError, MetaInbound, Outbound, PubKey, Result, Scope, SubId, Timestamp, Transport};
use messenger_dm::snapshot::{Applied, Known, Piece, KEY_REV};
use messenger_dm::DmService;
use messenger_ingress::{filters, Outbox};
use messenger_store::{events_raw, settings, Store};
use messenger_transport::RelayPool;
use nostr::key::Keys;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, Notify};

/// The snapshot was read at the start, or a piece of it was applied:
/// `{"rev", "complete", "changed", "start"}` — `start` for the reading at
/// the start of the session, after which the list is known. A signal
/// only: the page re-reads what it shows.
pub const UI_EVENT_RELATIONS: &str = "dm.relations";

/// How long the start waits for a first relay before it goes on without
/// the list.
pub(crate) const WAIT_FOR_RELAY: Duration = Duration::from_secs(5);
/// How long the relays are given to answer each of the two fetches.
pub(crate) const FETCH_PATIENCE: Duration = Duration::from_secs(5);
/// How long the start waits for the ingress loop to have applied what the
/// fetch brought: a list of thousands takes seconds on a fresh device.
const APPLY_WAIT: Duration = Duration::from_secs(30);
/// A decision taken here is published this long after it: the ones of a
/// moment (accept, then add) go as one revision.
pub(crate) const PUBLISH_AFTER: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(3) };
/// After a failed build the next try waits this long.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// A read of the list no relay answered is made again this long after,
/// then twice as long each time, up to `REREAD_MAX`.
const REREAD_FIRST: Duration = Duration::from_secs(5);
const REREAD_MAX: Duration = Duration::from_secs(60);

/// The pieces of the snapshot as the ingress loop brings them, fetched at
/// the start or live: what another device of mine decided takes effect
/// here without a restart.
pub struct RelationsHandler {
    dm: DmService,
}

impl RelationsHandler {
    pub fn new(dm: DmService) -> Self {
        Self { dm }
    }
}

#[async_trait]
impl Handler<MetaInbound> for RelationsHandler {
    async fn handle(&self, msg: MetaInbound, _ctx: &Context) -> Result<Vec<Effect>> {
        let MetaInbound::Relations { id, page, created_at, content, .. } = msg else { return Ok(vec![]) };
        // Locked: nothing can be read now; the fetch of the next session
        // brings the newest list anyway.
        let Some(keys) = self.dm.session_keys() else { return Ok(vec![]) };
        let (applied, mut effects) =
            self.dm.apply_relations_snapshot(&keys, &[Piece { id: Some(id), page, created_at: created_at.secs(), content }]).await?;
        if applied.rev.is_none() {
            return Ok(effects);
        }
        if applied.settings_changed {
            effects.extend(self.dm.sweep_requests(SystemClock.now().secs()).await?);
        }
        effects.extend(told(&applied, false));
        Ok(effects)
    }
}

/// What the page is told of an applied set.
fn told(applied: &Applied, start: bool) -> Vec<Effect> {
    let mut out = vec![Effect::Emit(UiEvent {
        name: UI_EVENT_RELATIONS.into(),
        payload: serde_json::json!({
            "rev": applied.rev, "complete": applied.complete, "changed": applied.changed.len(), "start": start,
        }),
    })];
    if !applied.changed.is_empty() || applied.chats_changed {
        // A stranger's chat may be gone, a contact may be new, a chat
        // muted, pinned or archived on another device of mine.
        out.push(Effect::Emit(UiEvent { name: messenger_dm::UI_EVENT_CHATS_UPDATED.into(), payload: serde_json::json!({}) }));
    }
    if applied.servers_changed {
        // A private server came from another device of mine, or went: the
        // page shows the list again, and the session listens to it.
        out.push(Effect::Emit(UiEvent { name: UI_EVENT_SERVERS_UPDATED.into(), payload: serde_json::json!({}) }));
    }
    if !applied.groups_forgotten.is_empty() {
        // Groups I forgot on another device of mine went from the store
        // here: the group driver lets go of their keys and subscriptions.
        out.push(Effect::Emit(UiEvent {
            name: messenger_dm::snapshot::UI_EVENT_GROUPS_FORGOTTEN.into(),
            payload: serde_json::json!({ "ids": applied.groups_forgotten }),
        }));
    }
    if !applied.groups_wanted.is_empty() {
        out.push(Effect::Emit(UiEvent {
            name: messenger_dm::snapshot::UI_EVENT_GROUPS_WANTED.into(),
            payload: serde_json::json!({
                "groups": applied.groups_wanted.iter().map(|w| serde_json::json!({ "id": w.group_id, "server": w.server, "creator": w.creator })).collect::<Vec<_>>(),
            }),
        }));
    }
    // A check of the safety code made or taken back on another device of
    // mine: the page reads the protection of that person again.
    out.extend(applied.pq_verified.iter().map(|peer| Effect::Emit(crate::pqsafety::verified_told(peer))));
    out.extend(welcomes_wanted(&applied.groups_wanted).into_iter().map(Effect::Send));
    out
}

/// My groups another device of mine is in and this one is not: their
/// welcomes to myself, asked by id of my inbox (the home set) or of each
/// group's server — the history of a new device reaches back only so far,
/// and these may be older. What comes goes the way of any welcome of mine.
fn welcomes_wanted(wanted: &[messenger_dm::snapshot::GroupWanted]) -> Vec<Outbound> {
    let mut by_scope: Vec<(Option<&str>, Vec<String>)> = Vec::new();
    for w in wanted {
        let server = w.server.as_deref();
        match by_scope.iter_mut().find(|(s, _)| *s == server) {
            Some((_, ids)) => ids.push(w.wrap_id.as_hex().to_string()),
            None => by_scope.push((server, vec![w.wrap_id.as_hex().to_string()])),
        }
    }
    by_scope
        .into_iter()
        .map(|(server, ids)| Outbound::Sync {
            scope: crate::scopes::of_server(server),
            filter: messenger_core::outbound::Filter(serde_json::json!({ "kinds": [1059], "ids": ids })),
            local: vec![],
        })
        .collect()
}

/// The task that opens the inbox of a session, in this order: the list,
/// then the live subscriptions (the snapshot, the inbox), then the
/// history catch-up. A task, not the start itself, so that a start
/// without relays is not held up by the wait for one.
///
/// Then, for as long as the session runs, it follows the list of my
/// private servers (`UI_EVENT_SERVERS_UPDATED`: one put in or removed
/// here, or taken from the snapshot of another device of mine): a server
/// that came is listened to and its history caught up, one that went is
/// let go (`private::Listening`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open_inbox(
    store: Store,
    relays: Arc<RelayService>,
    pool: Arc<RelayPool>,
    keys: Keys,
    dm: DmService,
    groups: crate::groups::GroupsDriver,
    outbox: Outbox,
    me: PubKey,
    started_at: Timestamp,
    ui: broadcast::Sender<UiEvent>,
    archive: Arc<crate::archive::ArchiveBridge>,
    whole: Arc<crate::session::WholeCatchUps>,
) {
    // Before the list is read: a server it brings is told while the start
    // is still under way, and must not be missed.
    let mut told = ui.subscribe();
    let heard = read_list(&store, &pool, &keys, &dm, &outbox, &me, &ui).await;
    // No relay answered in time: the start goes on without the list, and
    // a task of its own reads it until one does. Dropped with this task,
    // so it ends with the session.
    let _reread = (!heard).then(|| {
        AbortOnDrop(tokio::spawn(reread_list(
            store.clone(),
            pool.clone(),
            keys.clone(),
            dm.clone(),
            outbox.clone(),
            me.clone(),
            ui.clone(),
        )))
    });
    follow_list(&pool, &me).await;
    // The inbox on every server where peers may write to me: the home set
    // under the id it always had, each private server under its own, with a
    // catch-up and a cursor of its own (internal/messenger-wire.md,
    // «Серверы»). With no private server, the home set's alone, as before.
    // Each asks for nothing stored (`filters::dm_inbox`, `limit: 0`): the
    // catch-up below, sent after it, brings what the relays hold.
    let since = Timestamp(started_at.secs() - filters::DM_LIVE_MARGIN_SECS);
    let home = Outbound::Subscribe { id: SubId(filters::SUB_DM_LIVE.into()), filter: filters::dm_inbox(&me, since), scope: Scope::Own };
    if let Err(e) = pool.send(home).await {
        let _ = ui.send(UiEvent { name: "error".into(), payload: serde_json::json!({ "family": "inbox", "error": e.to_string() }) });
    }
    let mut listening = Listening::new(me.clone(), since);
    let mut servers: Vec<Option<String>> = vec![None];
    servers.extend(listening.follow(&store, &relays, &pool, &ui).await.into_iter().map(Some));
    // The home set first: a private server that is down holds back only
    // the ones after it.
    for server in servers {
        history_catch_up(store.clone(), pool.clone(), me.clone(), started_at, ui.clone(), server, archive.clone(), whole.clone()).await;
    }
    // After the history, which may bring welcomes of my own: each group I
    // am in gets one welcome to myself that my list can name, once. One
    // that waits for the word of the home relays about my own account
    // is not made now: the driver of the groups comes back to it
    // (`Outcome::waits`, `GroupsDriver::words_waited`).
    match groups.groups.welcomes_owed(&keys).await {
        Ok(outcome) => {
            if let Err(e) = groups.apply(outcome).await {
                eprintln!("messenger groups: welcomes to myself: {e}");
            }
        }
        Err(e) => eprintln!("messenger groups: welcomes to myself: {e}"),
    }
    loop {
        match told.recv().await {
            Ok(ev) if ev.name != UI_EVENT_SERVERS_UPDATED => continue,
            // A server that let me in: what its relay refused is asked again.
            Ok(ev) => {
                if let Some(id) = ev.payload.get(crate::private::access::JOINED).and_then(|v| v.as_str()) {
                    listening.forget(id);
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => return,
        }
        for server in listening.follow(&store, &relays, &pool, &ui).await {
            history_catch_up(store.clone(), pool.clone(), me.clone(), started_at, ui.clone(), Some(server), archive.clone(), whole.clone()).await;
        }
    }
}

/// The live subscription on my list; my list lives on the home set alone.
/// Sent again after a late read: the first went out to the same silence.
async fn follow_list(pool: &RelayPool, me: &PubKey) {
    let live = Outbound::Subscribe { id: SubId(filters::SUB_RELATIONS.into()), filter: filters::relations_live(me), scope: Scope::Own };
    if let Err(e) = pool.send(live).await {
        eprintln!("messenger relations: the list is not followed: {e}");
    }
}

/// The read of the list at the start: the first connected relay waited
/// for up to `WAIT_FOR_RELAY`, then one read (`read_once`). Whether a relay
/// answered; not in silent mode, nor without a relay in time.
async fn read_list(
    store: &Store,
    pool: &Arc<RelayPool>,
    keys: &Keys,
    dm: &DmService,
    outbox: &Outbox,
    me: &PubKey,
    ui: &broadcast::Sender<UiEvent>,
) -> bool {
    let deadline = tokio::time::Instant::now() + WAIT_FOR_RELAY;
    loop {
        if pool.is_silent() {
            return false;
        }
        if connected(pool).await {
            return read_once(store, pool, keys, dm, outbox, me, ui).await;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn connected(pool: &RelayPool) -> bool {
    pool.status().await.relays.iter().any(|r| r.state == RelayState::Connected)
}

/// The read again, after a start no relay answered: `REREAD_FIRST`, then
/// twice as long each time up to `REREAD_MAX`, or at once when the link
/// comes back, until a relay answers. Then the live subscription anew.
async fn reread_list(
    store: Store,
    pool: Arc<RelayPool>,
    keys: Keys,
    dm: DmService,
    outbox: Outbox,
    me: PubKey,
    ui: broadcast::Sender<UiEvent>,
) {
    let mut link = ui.subscribe();
    let mut wait = REREAD_FIRST;
    loop {
        let _ = tokio::time::timeout(wait, link_back(&mut link)).await;
        wait = (wait * 2).min(REREAD_MAX);
        if pool.is_silent() || !connected(&pool).await {
            continue;
        }
        if read_once(&store, &pool, &keys, &dm, &outbox, &me, &ui).await {
            follow_list(&pool, &me).await;
            return;
        }
    }
}

/// Until the page is told that the link is back (`"link"`, `ok`).
async fn link_back(link: &mut broadcast::Receiver<UiEvent>) {
    loop {
        match link.recv().await {
            Ok(ev) if ev.name == "link" && ev.payload["state"] == "ok" => return,
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

/// Whether the relays are owed this device's list after a read: only when
/// a relay answered, and holds no list or an older revision than the one
/// here (`local_rev`). A read no relay answered says nothing of them.
fn owed_after(fetched: Option<u64>, local_rev: u64, answered: bool) -> bool {
    answered && fetched.is_none_or(|rev| rev < local_rev)
}

/// One read of the snapshot from every connected relay, applied, and what
/// this device knows of the list after it. Whether a relay answered: when
/// none did, nothing is set, nothing is owed, and the list stays unknown.
/// When one did, the list is heard (`DmService::relations_heard`), and the
/// relays are owed a publication when they hold no list, or an older
/// revision than this device's, or a decision waits here: one of the last
/// run (the app closed inside `PUBLISH_AFTER`), or one taken before the
/// list was heard. The loop that publishes hears a mark only as it is set,
/// so the mark is set again now that the revision can continue from what
/// the relays hold.
async fn read_once(
    store: &Store,
    pool: &RelayPool,
    keys: &Keys,
    dm: &DmService,
    outbox: &Outbox,
    me: &PubKey,
    ui: &broadcast::Sender<UiEvent>,
) -> bool {
    let local_rev = local_rev(store).await;
    let (applied, effects) = match fetch_and_apply(store, pool, keys, dm, me).await {
        Ok(read) => read,
        Err(e) => {
            eprintln!("messenger relations: the list was not read: {e}");
            return false;
        }
    };
    dm.set_relations_heard(true);
    forward(outbox, ui, effects).await;
    dm.set_relations_known(match (applied.rev, applied.complete) {
        (None, _) => Known::No,
        (Some(_), true) => Known::Complete,
        (Some(_), false) => Known::Partial,
    });
    if applied.settings_changed {
        match dm.sweep_requests(SystemClock.now().secs()).await {
            Ok(fx) => forward(outbox, ui, fx).await,
            Err(e) => eprintln!("messenger requests: the queue was not swept: {e}"),
        }
    }
    forward(outbox, ui, told(&applied, true)).await;
    if owed_after(applied.rev, local_rev, true) || dm.relations_owed().await.unwrap_or(false) {
        if let Err(e) = dm.mark_relations_owed().await {
            eprintln!("messenger relations: {e}");
        }
    }
    if let Err(e) = dm.owe_wills_once().await {
        eprintln!("messenger relations: {e}");
    }
    true
}

/// A task aborted when its handle is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn local_rev(store: &Store) -> u64 {
    settings::get(store, KEY_REV).await.ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// The header, then the pages it names, from every connected relay. An
/// error when no relay answered either (`fetched`): that is no read.
async fn fetch_and_apply(store: &Store, pool: &RelayPool, keys: &Keys, dm: &DmService, me: &PubKey) -> Result<(Applied, Vec<Effect>)> {
    let my_key = keys.public_key();
    let mut found = fetched(store, pool, &filters::relations_header(me)).await?;
    let pages = found.iter().filter_map(|j| Piece::of_json(j, &my_key)).filter_map(|p| pages_named(keys, &p)).max().unwrap_or(1);
    if pages > 1 {
        found.extend(fetched(store, pool, &filters::relations_pages(me, pages)).await?);
    }
    let pieces: Vec<Piece> = found.iter().filter_map(|j| Piece::of_json(j, &my_key)).collect();
    dm.apply_relations_snapshot(keys, &pieces).await
}

/// What the relays of the home set that answered `filter` (EOSE) hold,
/// as the ingress loop kept it. `fetch_page` tells a relay that answered
/// with nothing from one that never answered, and is an error when none
/// did. What they sent goes through the ingress loop, which applies each
/// piece (`RelationsHandler`) and keeps it as seen: this waits for that,
/// then takes the events as kept, so the caller reads the set as a whole
/// for what it is, and what the loop applied changes nothing twice. An
/// event not kept within `APPLY_WAIT` makes the read an error too: the
/// set would lack it, and could be taken for less than the relay holds.
async fn fetched(store: &Store, pool: &RelayPool, filter: &messenger_core::outbound::Filter) -> Result<Vec<serde_json::Value>> {
    let answers = pool.fetch_page(filter, &Scope::Own, FETCH_PATIENCE).await?;
    let mut ids: Vec<String> = answers.into_iter().flat_map(|page| page.ids).collect();
    ids.sort();
    ids.dedup();
    let deadline = tokio::time::Instant::now() + APPLY_WAIT;
    let mut found = Vec::with_capacity(ids.len());
    for id in ids {
        loop {
            if let Some(json) = events_raw::raw_json(store, &id).await? {
                found.push(serde_json::from_str(&json)?);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(MessengerError::Transport(format!("event {id} of the list was not taken in {} s", APPLY_WAIT.as_secs())));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    Ok(found)
}

/// How many events a header names, when `piece` is a header this device
/// can read; the pages are fetched for the largest among the headers.
fn pages_named(keys: &Keys, piece: &Piece) -> Option<usize> {
    if piece.page != 0 {
        return None;
    }
    let plain = nostr::nips::nip44::decrypt(keys.secret_key(), &keys.public_key(), &piece.content).ok()?;
    let v: serde_json::Value = serde_json::from_str(&plain).ok()?;
    v["pages"].as_u64().map(|n| n as usize)
}

/// The effects of what the fetched list did, as the ingress sink carries
/// those of a live piece: sends through the outbox, the rest to the page.
async fn forward(outbox: &Outbox, ui: &broadcast::Sender<UiEvent>, effects: Vec<Effect>) {
    let mut sends = false;
    for e in effects {
        match e {
            Effect::Send(out) => match outbox.enqueue(out).await {
                Ok(_) => sends = true,
                Err(e) => eprintln!("messenger relations: {e}"),
            },
            Effect::Emit(ev) => {
                let _ = ui.send(ev);
            }
            Effect::Notify(n) => {
                let _ = ui.send(UiEvent { name: "notify".into(), payload: serde_json::to_value(n).unwrap_or_default() });
            }
        }
    }
    if sends {
        outbox.kick();
    }
}

/// While the session runs: a decision taken here (`owed`, rung by the
/// hook the service holds), then quiet for `PUBLISH_AFTER`, then one
/// revision of the whole list through the outbox. Nothing is published
/// when the mark was cleared meanwhile (a stale ring).
pub(crate) async fn publish_loop(dm: DmService, outbox: Outbox, keys: Keys, owed: Arc<Notify>) {
    loop {
        owed.notified().await;
        tokio::time::sleep(PUBLISH_AFTER).await;
        if !dm.relations_owed().await.unwrap_or(false) {
            continue;
        }
        if let Err(e) = publish_once(&dm, &outbox, &keys).await {
            eprintln!("messenger relations: the list was not published: {e}");
            tokio::time::sleep(RETRY_AFTER).await;
            let _ = dm.mark_relations_owed().await;
        }
    }
}

/// One revision of this device's list into the outbox (durable: the pump
/// publishes it, and retries). The mark is cleared before the build, so
/// a decision taken during it marks again; a failure marks again too.
/// `(0, 0)` when nothing was built: the list unheard, or nothing to say.
pub(crate) async fn publish_once(dm: &DmService, outbox: &Outbox, keys: &Keys) -> Result<(u64, usize)> {
    // Nothing while no relay was heard on my list: the mark stays, and the
    // read that hears one rings again (`read_once`).
    let Some((rev, events)) = dm.relations_publication(keys, SystemClock.now().secs()).await? else { return Ok((0, 0)) };
    let published = async {
        let n = events.len();
        for event in events {
            outbox.enqueue(Outbound::PublishOwn { event }).await?;
        }
        outbox.kick();
        Ok((rev, n))
    }
    .await;
    if published.is_err() {
        let _ = dm.mark_relations_owed().await;
    }
    published
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::EventId;
    use messenger_dm::snapshot::GroupWanted;

    /// Only a relay that answered says what it holds: silence owes
    /// nothing, whatever the revision here.
    #[test]
    fn the_list_is_owed_only_to_relays_that_answered() {
        for (fetched, local, answered, owed) in [
            (None, 0, false, false),
            (None, 7, false, false),
            (Some(3), 7, false, false),
            (None, 0, true, true),
            (None, 7, true, true),
            (Some(3), 7, true, true),
            (Some(7), 7, true, false),
            (Some(9), 7, true, false),
        ] {
            assert_eq!(owed_after(fetched, local, answered), owed, "{fetched:?} {local} {answered}");
        }
    }

    /// One ask by ids per place the welcomes wait in: my inbox for the
    /// groups of the home set, each private server for its own.
    #[test]
    fn the_welcomes_wanted_are_asked_by_id_where_they_wait() {
        let wanted = |n: u64, server: Option<&str>| GroupWanted {
            group_id: format!("{n:064x}"),
            wrap_id: EventId::parse(&format!("{:064x}", n + 100)).unwrap(),
            server: server.map(str::to_string),
            creator: None,
        };
        let asks = welcomes_wanted(&[wanted(1, None), wanted(2, Some("0123456789abcdef")), wanted(3, None)]);
        assert_eq!(asks.len(), 2);
        let Outbound::Sync { scope, filter, local } = &asks[0] else { panic!("{:?}", asks[0]) };
        assert_eq!(*scope, Scope::Own);
        assert!(local.is_empty());
        assert_eq!(filter.0, serde_json::json!({ "kinds": [1059], "ids": [format!("{:064x}", 101), format!("{:064x}", 103)] }));
        let Outbound::Sync { scope, .. } = &asks[1] else { panic!() };
        assert_eq!(*scope, Scope::Server { id: "0123456789abcdef".into() });
        assert!(welcomes_wanted(&[]).is_empty());
    }
}
