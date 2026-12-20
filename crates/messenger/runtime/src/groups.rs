// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Groups in the runtime: what the host calls, and what has to happen
//! around the group service: publishing, listening to the right groups,
//! fetching their history, and looking after the keys.

use crate::relays::RelayService;
use crate::scopes;
use crate::MessengerRuntime;
use messenger_core::traits::{RelayState, SystemClock, UiEvent};
use messenger_core::outbound::Filter;
use messenger_core::{Clock, MessengerError, Outbound, PubKey, RelayUrl, Result, Scope, SubId, SyncItem, TextFormat, Timestamp, Transport};
use messenger_dm::{ChatView, MessageView};
use messenger_groups::{GroupKind, GroupPq, GroupPqView, GroupService, GroupView, InviteView, OpBody, Outcome, Signal};
use messenger_archive::ArchiveScope;
use messenger_ingress::{filters, Outbox};
use messenger_store::{cursors, events_raw, groups as repo, servers, settings, Store};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, Mutex};

const SUB_GROUP_PROFILES: &str = "group-profiles";
/// The key records (kind 10390) of the members of my private groups, of
/// each server its own: what the mark «группа защищена» and the upgrade
/// of a group's key wait for.
const SUB_GROUP_PQ_KEYS: &str = "group-pq-keys";
/// A key of a group that is missing on this device (`Signal::Keys`) is
/// asked of the members this long after it was noticed, when it is still
/// missing: past the last of the asks for its page (`PAGE_ASK_AFTER`,
/// 378 s in all from the first), so that a page that is only late is
/// never doubled by a request.
const KEY_REQUEST_AFTER: Duration = Duration::from_secs(390);
/// The key records heard of (`Signal::PqKey`) are gathered for this long
/// before the groups look at them: a session starts with one of every
/// member followed.
const PQ_NEWS_SETTLE: Duration = Duration::from_secs(2);
/// How often the secret of this device is looked at for a change
/// (`GroupService::pq_secret_changes`).
const PQ_SECRET_TICK: Duration = Duration::from_secs(5);

/// The post-quantum keys as the group service needs them
/// (`messenger_groups::GroupPq`), over what the runtime keeps of them
/// (`crate::pqkeys`): the cache of key records, the secret of this
/// device, one bounded look at the relays for records not held, and the
/// word of the relays that somebody has none.
pub(crate) struct GroupPqBridge {
    pq: Arc<crate::pqkeys::PqKeys>,
    identity: Arc<messenger_identity::IdentityService>,
}

impl GroupPqBridge {
    pub(crate) fn new(pq: Arc<crate::pqkeys::PqKeys>, identity: Arc<messenger_identity::IdentityService>) -> Self {
        Self { pq, identity }
    }
}

#[async_trait::async_trait]
impl GroupPq for GroupPqBridge {
    /// The very answer the wraps are sealed by (`pqkeys::Directory`): a
    /// note that carries a key of a group and the envelope of that key
    /// never disagree on whether somebody has a post-quantum key.
    async fn key_of(&self, who: &PubKey, me: &PubKey) -> Result<Option<veydan_pq::KemPublicKey>> {
        self.pq.held(who, me).await
    }

    /// One question per 500 of `who` to the relays of `server`, the very
    /// one the wraps ask (`PqKeys::look`, `PqKeys::ask_word`): what comes
    /// goes through the ratchet of the key records, a whole answer leaves
    /// the word «no record» about each of them still without a key, and
    /// that word is what a classical envelope goes by ([`Self::no_record`]).
    /// An account whose key was asked within `pqkeys::ASK_GAP_SECS` — here
    /// or by the lookup of one key that a wrap starts — is not looked for
    /// again; a look that was not answered whole does not count, whoever
    /// let it run out: a relay that is connected and says nothing said
    /// nothing of anybody, and marking its silence as asked kept a member
    /// out of every look for an hour, a classical envelope each time (row
    /// 138 of §11 of internal/pq-plan.md, round 7). A live subscription
    /// of key records that names the account stands for no look: the pool
    /// hears its end at once and what it brought waits for the ingress
    /// (round 5).
    async fn ensure(&self, who: &[PubKey], server: Option<&str>, me: &PubKey) {
        let due = self.pq.asked_now(who, server);
        if due.is_empty() {
            return;
        }
        self.pq.look(&due, server, me, false).await;
    }

    /// One look for `who`, whatever was asked before and whatever a live
    /// subscription answered: what lets in somebody out of the gate of the
    /// ingress asks once more, so that a look an hour ago that found
    /// nothing does not bring a new key in mixed envelopes now (the second
    /// review of task 5б, G). Marked as asked, as any look. Asked only
    /// when the relays answered whole or the key of each of `who` is held
    /// after it: one that let the question run out may hold the key (the
    /// third re-review of the branch, 7).
    async fn ensure_now(&self, who: &[PubKey], server: Option<&str>, me: &PubKey) -> bool {
        self.pq.mark_asked(who, server);
        if self.pq.look(who, server, me, true).await {
            return true;
        }
        for p in who {
            if !matches!(self.pq.held(p, me).await, Ok(Some(_))) {
                return false;
            }
        }
        true
    }

    /// The word of the relays the wraps go by (`pqkeys::Directory`): a
    /// whole «none» said within its hour about somebody else
    /// (`PqKeys::none_known`), the word of the home relays of this session
    /// about my own account.
    async fn no_record(&self, who: &PubKey, server: Option<&str>, me: &PubKey) -> Result<bool> {
        messenger_dm::PqDirectory::no_record(&crate::pqkeys::Directory(self.pq.clone()), me, who, server).await
    }

    /// The loop of the session asks behind and tells when the word came
    /// (`PqKeys::want_word`, `pq.peer_word`).
    fn word_wanted(&self, who: &PubKey, server: Option<&str>, me: &PubKey) {
        messenger_dm::PqDirectory::word_wanted(&crate::pqkeys::Directory(self.pq.clone()), me, who, server);
    }

    /// A read that failed for a while (the database, a closed box) is an
    /// `Err`, never «none»: the envelope it was read for is tried again
    /// soon (`GroupService::pq_retry_round`), not kept until the secret
    /// changes. A stored secret that is corrupt, or that the box no longer
    /// decrypts (`StoredPq::Unreadable`, the `Crypto` of
    /// `IdentityService::pq`), heals only when a secret is written again,
    /// which moves `secret_changes` by itself: it is «no secret», or every
    /// group would be looked at again for ever ([`secret_read`]).
    async fn secret(&self) -> Result<Option<veydan_pq::KemSecret>> {
        Ok(secret_read(self.identity.pq().await)?.map(|pq| pq.secret.kem()))
    }

    /// The earlier secrets: a stored list that does not read is none
    /// already (`IdentityService::pq_earlier`); a failure of the store is
    /// the `Err`, as of [`Self::secret`].
    async fn earlier(&self) -> Result<Vec<veydan_pq::KemSecret>> {
        Ok(self
            .identity
            .pq_earlier()
            .await?
            .iter()
            .map(|pq| pq.secret.kem())
            .collect())
    }

    /// `PqState::Ready` of `pqkeys`: the secret here is the one the
    /// record of the account this device holds names. A state that does
    /// not read (the database, the secret store) is no readiness: a hybrid
    /// key is then not asked for, and the asking comes with the next
    /// stir of the group.
    async fn ready(&self, me: &PubKey) -> bool {
        matches!(self.pq.state(me).await, Ok(crate::pqkeys::PqState::Ready))
    }

    fn secret_changes(&self) -> u64 {
        self.identity.pq_changes()
    }
}

/// What a read of the secret of this device tells the groups: a secret
/// that does not read as stored (`Crypto`: a broken form, a box that no
/// longer decrypts it) and no identity are «no secret», for nothing but a
/// new secret heals them and its writing is a change of the secret; any
/// other failure (the database, a closed box) is the error, retried.
fn secret_read(
    read: Result<Option<messenger_identity::PqIdentity>>,
) -> Result<Option<messenger_identity::PqIdentity>> {
    match read {
        Err(MessengerError::Crypto(_) | MessengerError::NotLoggedIn) => Ok(None),
        other => other,
    }
}

const WAIT_FOR_RELAY: Duration = Duration::from_secs(60);
/// The first gap before the key of an invited is asked again for a put-off
/// admission, and the most it grows to (`GroupsDriver::admit_now`).
const ADMIT_AGAIN: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(60) };
const ADMIT_AGAIN_MAX: Duration = if cfg!(test) { Duration::from_millis(600) } else { Duration::from_secs(15 * 60) };
/// The first gap before the care of the key comes back to a group a key
/// of which waits for the word of the relays about somebody
/// (`GroupsDriver::words_waited`), and the most it grows to: the gaps of
/// the loop that asks for the word (`pqkeys::WORD_GAP`, `WORD_GAP_MAX`).
const WORDS_AGAIN: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(5) };
const WORDS_AGAIN_MAX: Duration = if cfg!(test) { Duration::from_millis(600) } else { Duration::from_secs(5 * 60) };
/// After the history was asked for: time for it to be read before the
/// keys are looked after.
const SETTLE_AFTER_SYNC: Duration = Duration::from_secs(4);
/// How long the groups of a run of the history that a connected relay
/// asked did not answer wait before they are asked again, by the tries in
/// a row that went so (the backoff of the DM catch-up's loop).
const PARTIAL_AGAIN: [Duration; 4] = if cfg!(test) {
    [Duration::from_millis(200), Duration::from_millis(200), Duration::from_millis(400), Duration::from_millis(400)]
} else {
    [Duration::from_secs(10), Duration::from_secs(20), Duration::from_secs(40), Duration::from_secs(60)]
};
/// How often the store is asked whether the events of a window of the
/// past have all arrived, and for how long at most: a window that brings
/// nothing answers in half a second, a full one when its events are in.
const WINDOW_POLL: Duration = Duration::from_millis(250);
const WINDOW_SETTLE: Duration = Duration::from_secs(20);
/// Windows in a row that brought nothing before the group's past counts
/// as fetched to the end.
const WINDOW_MISSES_ENOUGH: u32 = 2;
/// At most this many events are asked for in one window of the past.
pub const HISTORY_WINDOW_MAX: u32 = 1_000;
pub(crate) const MAX_PROFILE_AUTHORS: usize = 500;
const KIND_GROUP_EVENT: u16 = 9;
/// The journal of a group on the relay, kept for ever (`messenger_core::envelope::KIND_GROUP_JOURNAL`).
const KIND_GROUP_JOURNAL: u16 = messenger_core::envelope::KIND_GROUP_JOURNAL;
/// What a relay holds of a group and this device compares against it.
const GROUP_KINDS: [u16; 2] = [KIND_GROUP_EVENT, KIND_GROUP_JOURNAL];
/// A page of the key envelopes of a group operation
/// (`messenger_core::envelope::KIND_GROUP_KEY_PAGE`): never listened to,
/// never compared, asked for by its id when this device needs it.
const KIND_GROUP_KEY_PAGE: u16 = messenger_core::envelope::KIND_GROUP_KEY_PAGE;
/// A page of key envelopes this device waits for (`Signal::Pages`) is
/// asked of the group's relay after each of these in turn, for as long as
/// it is still waited for: the page is published before the operation
/// that names it, but the outbox of its author sends several events at a
/// time, and a relay may store the page a moment after the operation.
const PAGE_ASK_AFTER: [Duration; 5] =
    [Duration::from_millis(300), Duration::from_secs(3), Duration::from_secs(15), Duration::from_secs(60), Duration::from_secs(300)];
/// After those, a page still waited for is asked for once in this long
/// at most, when the group next stirs (an event of it, the start of a
/// session, the care of its key).
const PAGE_ASK_AGAIN: Duration = Duration::from_secs(10 * 60);
/// The ids of pages remembered as asked for, at most (all groups
/// together).
const PAGE_IDS_MAX: usize = 2_000;
/// `msg_settings`: what `heal_journal` found of the group's journal under
/// its own kind, as `ops:<n>`: the journal of `n` operations was all there,
/// or was published anew from this device. A journal grown since (an
/// operation that came by kind 9 alone) is looked at again; a value of
/// before (`seen`, a bare count) is looked at once more.
fn journal_published_key(group_id: &str) -> String {
    format!("groups.journal_published.{group_id}")
}

fn journal_published_value(ops: usize) -> String {
    format!("ops:{ops}")
}

/// A gap in a group's journal (`Signal::JournalGap`) is looked at after
/// this: a history that comes newest first leaves one for a moment.
const GAP_SETTLE: Duration = Duration::from_secs(3);
/// An operation the journal waits for is asked of the relay once in this
/// long at most.
const GAP_ASK_AGAIN: Duration = Duration::from_secs(10 * 60);
/// The ids of missing operations remembered as asked for, at most (all
/// groups together); one past it counts as not asked yet.
const GAP_IDS_MAX: usize = 2_000;
/// One group's journal is asked for no more often than this, whatever its
/// gap: a group with more missing operations than are remembered is not
/// asked on every event.
const GAP_GROUP_EVERY: Duration = Duration::from_secs(30);

/// Where «load earlier» of a group stands (`msg_settings`): the oldest
/// bound asked for and how many windows in a row brought nothing, as
/// `<before> <misses>`. Not `group.<id>.oldest_fetched` of before
/// ROO-1170, which counted a window no relay answered as a miss too: a
/// group's past ended there by two drops of the link is asked again, and
/// that key, never read, goes with the group.
fn oldest_fetched_key(group_id: &str) -> String {
    format!("group.{group_id}.past_answered")
}

async fn oldest_fetched(store: &Store, group_id: &str) -> Option<(i64, u32)> {
    let value = settings::get(store, &oldest_fetched_key(group_id)).await.ok()??;
    let mut parts = value.split(' ');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The group's place in its past goes with it, the key of before
/// ROO-1170 too: a later join starts over.
async fn forget_past(store: &Store, group_id: &str) {
    let _ = settings::delete(store, &oldest_fetched_key(group_id)).await;
    let _ = settings::delete(store, &format!("group.{group_id}.oldest_fetched")).await;
}

/// A window of the past was answered: a full one moves the bound down and
/// starts the count of misses again, an empty one at the bound counts.
async fn note_window(store: &Store, group_id: &str, before: i64, received: u32) {
    let (bound, misses) = oldest_fetched(store, group_id).await.unwrap_or((i64::MAX, 0));
    let misses = if received > 0 { 0 } else { misses + 1 };
    let _ = settings::set(store, &oldest_fetched_key(group_id), &format!("{} {misses}", before.min(bound))).await;
}

/// From where the history of a group held up to its server's cursor is
/// asked (`GroupsDriver::plan`): the cursor less the margin of the clocks
/// and the allowance for a late delivery.
pub(crate) fn group_since(cursor: i64) -> i64 {
    (cursor - filters::GROUP_LIVE_MARGIN_SECS - filters::LATE_SECS).max(0)
}

/// How the relays answered a request of the groups' history
/// (`request_since`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answered {
    /// A relay answered and no connected relay asked failed to.
    Whole,
    /// A relay answered, and a connected relay asked did not (the pool
    /// names it in `rejected_by`): what only it holds may be missing.
    Partial,
    /// No relay answered: nothing was fetched.
    No,
}

/// Ask the relays of `scope` (the server the groups live on) for
/// everything of `ids` since `since` that this device lacks: every local
/// id of the window goes along, so that Negentropy sends back only what is
/// missing. How the relays answered: a request no relay answered (a link
/// dead under a «connected» status) fetched nothing, and the cursor stays
/// where it was (audit §0.1, §4.1); one a relay asked did not answer is
/// asked again before the cursor moves (`GroupsDriver::history_run`).
pub(crate) async fn request_since(
    store: &Store,
    transport: &dyn Transport,
    scope: Scope,
    ids: &[String],
    since: Option<i64>,
) -> Result<Answered> {
    // A server hears of the ids of its own groups alone: what this device
    // holds of the groups of other servers is none of its business. A
    // private server's are those of `ids`; the home set's all but those of
    // the groups of private servers.
    let since_at = since.unwrap_or(0);
    let local = match &scope {
        Scope::Server { .. } => {
            let mut items = Vec::new();
            for id in ids {
                for kind in GROUP_KINDS {
                    items.extend(events_raw::items_tagged_since(store, kind, id, since_at).await.unwrap_or_default());
                }
            }
            items
        }
        _ => {
            let mut items = Vec::new();
            for kind in GROUP_KINDS {
                items.extend(events_raw::items_since(store, kind, since_at).await.unwrap_or_default());
            }
            let mut elsewhere = HashSet::new();
            for g in repo::list(store).await.unwrap_or_default() {
                // A group of a private server, or of one removed on
                // purpose (`servers::group_closed`): not the home set's.
                if !matches!(servers::of_group(store, &g.id).await, Ok(None)) {
                    for kind in GROUP_KINDS {
                        let theirs = events_raw::items_tagged_since(store, kind, &g.id, since_at).await.unwrap_or_default();
                        elsewhere.extend(theirs.into_iter().map(|(id, _)| id.as_hex().to_string()));
                    }
                }
            }
            if !elsewhere.is_empty() {
                items.retain(|(id, _)| !elsewhere.contains(id.as_hex()));
            }
            items
        }
    }
    .into_iter()
    .map(|(id, at)| SyncItem { id, created_at: Timestamp(at) })
    .collect();
    let filter = filters::group_events(ids, since.map(Timestamp));
    let ack = transport.send(Outbound::Sync { scope, filter, local }).await?;
    Ok(match (ack.accepted_by.is_empty(), ack.rejected_by.is_empty()) {
        (true, _) => Answered::No,
        (false, true) => Answered::Whole,
        (false, false) => Answered::Partial,
    })
}

/// Ask the relays of `scope` for the journal of `group_id` under
/// `KIND_GROUP_JOURNAL`, whatever its age, that this device lacks: the
/// local ids of the group's journal go along. The relay knows the outer
/// events alone, not the ids of the operations inside them, so a lost
/// operation is asked for this way and not by its id. Whether any relay
/// answered.
pub(crate) async fn request_journal(store: &Store, transport: &dyn Transport, scope: Scope, group_id: &str) -> Result<bool> {
    let local = events_raw::items_tagged_since(store, KIND_GROUP_JOURNAL, group_id, 0)
        .await?
        .into_iter()
        .map(|(id, at)| SyncItem { id, created_at: Timestamp(at) })
        .collect();
    let filter = Filter(serde_json::json!({ "kinds": [KIND_GROUP_JOURNAL], "#h": [group_id] }));
    let ack = transport.send(Outbound::Sync { scope, filter, local }).await?;
    Ok(!ack.accepted_by.is_empty())
}

/// Ask the relays of `scope` (the group's server) for pages of key
/// envelopes by the ids of their events, which the operations of the
/// journal name. Nothing local goes along: a page is kept nowhere once
/// its key is taken. A filter by ids passes the read policy of a relay
/// whoever asks, and a page says nothing to one who has not the key of
/// the group. Whether any relay answered.
pub(crate) async fn request_pages(transport: &dyn Transport, scope: Scope, ids: &[String]) -> Result<bool> {
    let filter = Filter(serde_json::json!({ "kinds": [KIND_GROUP_KEY_PAGE], "ids": ids }));
    let ack = transport.send(Outbound::Sync { scope, filter, local: Vec::new() }).await?;
    Ok(!ack.accepted_by.is_empty())
}

/// Ask the relays of `scope` (the group's server) for one window of a
/// group's past: the newest `limit` events up to `before` that this device
/// lacks. The local side of the comparison is this group's events of the
/// same window and nothing else, so the relays see the same set they hold.
/// How many of them this device already had.
pub(crate) async fn request_window(
    store: &Store,
    transport: &dyn Transport,
    scope: Scope,
    group_id: &str,
    before: i64,
    limit: u32,
) -> Result<(usize, bool)> {
    let local = events_raw::items_tagged_until(store, KIND_GROUP_EVENT, group_id, before).await?;
    let known = local.len();
    let local = local.into_iter().map(|(id, at)| SyncItem { id, created_at: Timestamp(at) }).collect();
    let filter = filters::group_events_until(&[group_id.to_string()], Timestamp(before), limit as usize);
    let ack = transport.send(Outbound::Sync { scope, filter, local }).await?;
    Ok((known, !ack.accepted_by.is_empty()))
}

/// What an ask of a group's journal (`request_journal`) brought arrives
/// on the stream and is stored once it is read: waited for until the
/// count of the group's journal here stands still.
async fn settle_journal(store: &Store, group_id: &str) {
    let count = || async { events_raw::items_tagged_since(store, KIND_GROUP_JOURNAL, group_id, 0).await.map(|v| v.len()).unwrap_or(0) };
    let deadline = tokio::time::Instant::now() + WINDOW_SETTLE;
    let mut last = count().await;
    let mut still = 0;
    while tokio::time::Instant::now() < deadline && still < 2 {
        tokio::time::sleep(WINDOW_POLL).await;
        let now = count().await;
        if now == last {
            still += 1;
        } else {
            still = 0;
            last = now;
        }
    }
}

/// One window of the past asked of `transport` and counted. A window no
/// relay answered (a link dead under a «connected» status, a timeout) says
/// nothing of the group's past: it is no miss, and an error.
async fn window_of_past(
    store: &Store,
    transport: &dyn Transport,
    scope: Scope,
    group_id: &str,
    before: i64,
    limit: u32,
) -> Result<u32> {
    let (known, answered) = request_window(store, transport, scope, group_id, before, limit).await?;
    let received = settle_window(store, group_id, before, known).await;
    if !answered && received == 0 {
        return Err(MessengerError::Transport("no relay answered".into()));
    }
    note_window(store, group_id, before, received).await;
    Ok(received)
}

/// What the relays sent arrives on the stream and reaches the store once
/// it is applied, so the window is counted until the count stands still.
/// How many events the window brought.
async fn settle_window(store: &Store, group_id: &str, before: i64, known: usize) -> u32 {
    let deadline = tokio::time::Instant::now() + WINDOW_SETTLE;
    let mut last = known;
    let mut still = 0;
    loop {
        tokio::time::sleep(WINDOW_POLL).await;
        let now = events_raw::items_tagged_until(store, KIND_GROUP_EVENT, group_id, before).await.map(|v| v.len()).unwrap_or(last);
        if now == last {
            still += 1;
            if still >= 2 {
                break;
            }
        } else {
            still = 0;
            last = now;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    last.saturating_sub(known) as u32
}

/// The plan of one run of the history (`GroupsDriver::plan`): for each
/// server and `since`, the groups asked together.
type HistoryPlan = Vec<(Option<String>, Option<i64>, Vec<String>)>;

/// The catch-ups of the groups' history (`GroupsDriver::want_history`):
/// the groups asked for since the run under way took its own, and whether
/// a run is under way. One run at a time: a link that drops every few
/// seconds asked the whole history of every group on top of the run
/// before.
#[derive(Default)]
struct Histories {
    wanted: HashSet<String>,
    running: bool,
    /// The runs in a row, by group, that some relays answered and a
    /// connected one asked did not (`history_run`): up to
    /// `session::PARTIAL_TRIES`. A whole answer clears a group's count, a
    /// new call (`resync`, the start of a session) all of them.
    partial: HashMap<String, usize>,
    /// What each run asked, in order, and how many ran at once at most.
    #[cfg(test)]
    runs: Vec<HistoryPlan>,
    #[cfg(test)]
    inside: usize,
    #[cfg(test)]
    peak: usize,
}

/// Clears `Histories::running` when the runner ends in any way but its
/// own (a panic, the runtime dropping the task); the runner's own end
/// clears it under the lock that found nothing wanted.
struct Runner {
    histories: Arc<std::sync::Mutex<Histories>>,
    done: bool,
}

impl Drop for Runner {
    fn drop(&mut self) {
        if !self.done {
            self.histories.lock().unwrap_or_else(|p| p.into_inner()).running = false;
        }
    }
}

/// Everything the groups need from the runtime, cloneable into tasks.
#[derive(Clone)]
pub struct GroupsDriver {
    pub(crate) groups: GroupService,
    pub(crate) store: Store,
    pub(crate) relays: Arc<RelayService>,
    pub(crate) outbox: Outbox,
    pub(crate) ui: broadcast::Sender<UiEvent>,
    /// Groups whose history was asked for in this session (queued, under
    /// way or answered): `resubscribe` asks for the others.
    synced: Arc<Mutex<HashSet<String>>>,
    /// Groups whose past this session holds up to their server's cursor:
    /// those with a log at the start of the session (`catch_up`), and each
    /// whose history the relays answered since (every connected relay
    /// asked, or the last of the tries of a partial answer,
    /// `history_run`). Their history is asked from the cursor (`plan`); a
    /// group not in it (joined in this session, its first run not answered
    /// yet, listened to again) gets all of it.
    covered: Arc<Mutex<HashSet<String>>>,
    /// The catch-ups of the groups' history, one run at a time
    /// (`want_history`).
    histories: Arc<std::sync::Mutex<Histories>>,
    /// The private servers whose groups are listened to now, each under a
    /// subscription of its own (the home set's is `SUB_GROUPS`).
    listened: Arc<Mutex<HashSet<String>>>,
    /// The private servers this session has taken up the groups of: those
    /// of its start, and each that came since (`servers_changed`).
    servers_known: Arc<Mutex<HashSet<String>>>,
    /// The archive of the conversation: how far it reaches, and whether a
    /// fresh database should wait for it (`crate::archive`).
    archive: Arc<crate::archive::ArchiveBridge>,
    /// Groups whose journal `heal_journal` looked at in this session: at
    /// most once each.
    healed: Arc<Mutex<HashSet<String>>>,
    /// Groups a look at a gap of the journal is due for (`journal_gap`).
    gaps: Arc<Mutex<HashSet<String>>>,
    /// Ids of missing operations asked of the relay, and when.
    asked: Arc<Mutex<HashMap<String, tokio::time::Instant>>>,
    /// Groups whose journal was asked for, and when.
    asked_groups: Arc<Mutex<HashMap<String, tokio::time::Instant>>>,
    /// Groups whose pages of key envelopes are being asked for now
    /// (`pages_wanted`): one round of asks per group at a time.
    paging: Arc<Mutex<HashSet<String>>>,
    /// Ids of pages asked of the relay: how many times, and when last.
    asked_pages: Arc<Mutex<HashMap<String, (usize, tokio::time::Instant)>>>,
    /// The put-off admissions running now, as (group, invited): one at a
    /// time each, whichever sweep or signal started it.
    admitting: Arc<std::sync::Mutex<HashSet<(String, String)>>>,
    /// The groups a key of which waits for the word of the relays, each
    /// with its task ([`Self::words_waited`]).
    wording: Arc<std::sync::Mutex<HashMap<String, bool>>>,
    /// Groups a request for a missing key is due for (`keys_wanted`): one
    /// wait per group at a time.
    keying: Arc<Mutex<HashSet<String>>>,
    /// The accounts whose key record came since the groups last looked
    /// (`pq_key_heard`), and whether a look is on its way.
    pq_news: Arc<Mutex<(HashSet<PubKey>, bool)>>,
    /// Whether the members are about to be followed anew (`members_changed`).
    following: Arc<Mutex<bool>>,
    /// The servers whose members' key records are followed now.
    pq_followed: Arc<Mutex<HashSet<Option<String>>>>,
}

impl GroupsDriver {
    pub(crate) fn new(
        groups: GroupService,

        store: Store,
        relays: Arc<RelayService>,
        outbox: Outbox,
        ui: broadcast::Sender<UiEvent>,
        archive: Arc<crate::archive::ArchiveBridge>,
    ) -> Self {
        Self {
            groups,
            store,
            relays,
            outbox,
            ui,
            synced: Arc::default(),
            covered: Arc::default(),
            histories: Arc::default(),
            listened: Arc::default(),
            servers_known: Arc::default(),
            archive,
            healed: Arc::default(),
            gaps: Arc::default(),
            asked: Arc::default(),
            asked_groups: Arc::default(),
            paging: Arc::default(),
            asked_pages: Arc::default(),
            admitting: Arc::default(),
            wording: Arc::default(),
            keying: Arc::default(),
            pq_news: Arc::default(),
            following: Arc::default(),
            pq_followed: Arc::default(),
        }
    }

    /// `ids` by the server each group lives on (`None`: the home set), in
    /// the order given. A group whose server is not read is left out: a
    /// group of a private server removed on purpose is closed
    /// (`servers::group_closed`), and none is asked of the home set in its
    /// stead.
    async fn by_server(&self, ids: &[String]) -> BTreeMap<Option<String>, Vec<String>> {
        let mut parts: BTreeMap<Option<String>, Vec<String>> = BTreeMap::new();
        for id in ids {
            match scopes::server_of_group(&self.store, id).await {
                Ok(server) => parts.entry(server).or_default().push(id.clone()),
                Err(e) if servers::is_unknown(&e) => {}
                Err(e) => eprintln!("messenger groups: the server of a group was not read, it is not asked: {e}"),
            }
        }
        parts
    }

    /// The list of my private servers changed (`UI_EVENT_SERVERS_UPDATED`:
    /// one put in or removed here, or by the snapshot of another device of
    /// mine). What the groups of a removed one left outside the store goes
    /// (`GroupService::forget_gone`); the pool takes the relays as they now
    /// are; the groups here that now live on a server that came (their
    /// relay was no server of mine) catch up its past by its cursor; and
    /// the subscriptions follow: `groups@<id>` of a server my groups live
    /// on, none of one they no longer do. Without a session only the first.
    /// Nothing more when the servers are those this session knows.
    pub(crate) async fn servers_changed(&self) {
        if let Err(e) = self.groups.forget_gone().await {
            eprintln!("messenger groups: what the groups of a removed server left was not forgotten: {e}");
        }
        if self.groups.signer().is_none() {
            return;
        }
        let now: HashSet<String> = scopes::private_servers(&self.store).await.into_iter().collect();
        let came: HashSet<String> = {
            let mut known = self.servers_known.lock().await;
            if *known == now {
                return;
            }
            let came = now.difference(&known).cloned().collect();
            *known = now;
            came
        };
        // A server came or went: a segment of the archive parked for want
        // of it may go now, or is to be parked (`crate::archive`).
        self.archive.wake();
        if let Err(e) = self.relays.reload().await {
            eprintln!("messenger groups: the relays were not reloaded: {e}");
        }
        if !came.is_empty() {
            // A welcome held for the relay of a server I had not is read
            // now that it is mine (`GroupService::on_welcome`).
            if let Some(keys) = self.groups.signer() {
                match self.groups.welcomes_of_servers_that_came(&keys).await {
                    Ok(o) => {
                        if let Err(e) = self.apply(o).await {
                            eprintln!("messenger groups: a held welcome was not carried out: {e}");
                        }
                    }
                    Err(e) => eprintln!("messenger groups: the held welcomes were not read: {e}"),
                }
            }
            let ids = self.groups.watched().await.unwrap_or_default();
            for (server, part) in self.by_server(&ids).await {
                if server.as_ref().is_some_and(|s| came.contains(s)) {
                    // Asked anew, of their server: what the home set gave
                    // them is not what it holds. `resubscribe` below asks,
                    // once their subscription is out.
                    {
                        let mut synced = self.synced.lock().await;
                        for g in &part {
                            synced.remove(g);
                        }
                    }
                    self.catch_up(server, part).await;
                }
            }
        }
        self.resubscribe().await;
    }

    /// Private server `id` let this device in (a join, «Режимы доступа
    /// сервера»): what its relay refused before is asked again. Its groups
    /// here catch up their past there, and the subscriptions are sent anew
    /// (`nostr-sdk` drops one the relay closed with `restricted:`).
    pub(crate) async fn server_joined(&self, id: &str) {
        if self.groups.signer().is_none() {
            return;
        }
        let ids = self.groups.watched().await.unwrap_or_default();
        for (server, part) in self.by_server(&ids).await {
            if server.as_deref() == Some(id) {
                {
                    let mut synced = self.synced.lock().await;
                    for g in &part {
                        synced.remove(g);
                    }
                }
                self.catch_up(server, part).await;
            }
        }
        self.resubscribe().await;
    }

    fn me(&self) -> Option<PubKey> {
        self.groups.signer().and_then(|k| PubKey::parse(&k.public_key().to_hex()))
    }

    /// Carry out what an action led to.
    pub(crate) async fn apply(&self, outcome: Outcome) -> Result<()> {
        // Everything of one outcome is queued as one: an operation whose
        // key envelopes travel in pages is the pages and then itself, and
        // a crash between two of them must not leave a half of it queued.
        if !outcome.publish.is_empty() {
            self.outbox.enqueue_all(outcome.publish).await?;
            self.outbox.kick();
        }
        // The notes are queued: the keys they hand over are owed no more.
        // Not before — a process that stops between the two would lose
        // both the note and the debt (`GroupService::serve_owed`).
        if !outcome.handed.is_empty() {
            if let Err(e) = self.groups.owed_handed(&outcome.handed).await {
                eprintln!("messenger groups: keys handed over stay owed, and are handed over once more: {e}");
            }
        }
        for ev in outcome.events {
            let _ = self.ui.send(ev);
        }
        for notice in outcome.notify {
            let _ = self.ui.send(UiEvent { name: "notify".into(), payload: serde_json::to_value(notice).unwrap_or_default() });
        }
        for n in outcome.notes {
            eprintln!("messenger groups: {n}");
        }
        if outcome.resubscribe {
            self.resubscribe().await;
            // My membership of a group changed (its welcome landed): a
            // segment of the archive parked for want of its row may go now.
            self.archive.wake();
        }
        for g in outcome.maintain {
            self.maintain_later(g);
        }
        for g in outcome.gaps {
            self.journal_gap(g);
        }
        for g in outcome.pages {
            self.pages_wanted(g);
        }
        for g in outcome.keys {
            self.keys_wanted(g);
        }
        if outcome.members {
            self.members_changed();
        }
        for (g, who) in outcome.admit {
            self.admit_later(g, who);
        }
        for g in outcome.waits {
            self.words_waited(g);
        }
        Ok(())
    }

    /// Groups I forgot on another device of mine went from the store here
    /// (the snapshot of my relations): their keys and links leave the
    /// secret store, what is held of them in memory goes, and the session
    /// stops listening to them.
    async fn groups_forgotten(&self) {
        if let Err(e) = self.groups.forget_gone().await {
            eprintln!("messenger groups: what the groups forgotten on another device left was not forgotten: {e}");
        }
        self.resubscribe().await;
    }

    /// Groups another device of mine is in and this one has not got, by the
    /// snapshot of my relations. Their welcomes to myself are asked by id
    /// beside this; when the relay's term took a welcome, nothing would
    /// come. With an archive of the conversation the keys come from it, and
    /// the journal lives on the relay for ever (`KIND_GROUP_JOURNAL`): each
    /// such group is made one I am getting into (`await_journal`), so that
    /// the session listens to it and asks its history, and the journal
    /// makes me joined. Without an archive nothing is made: a row that
    /// nothing can fill would stand in the list for nothing.
    async fn groups_wanted(&self, payload: &serde_json::Value) {
        if self.archive.hooks().is_none() {
            return;
        }
        let Some(me) = self.me() else { return };
        let Some(groups) = payload["groups"].as_array() else { return };
        let mut changed = false;
        for g in groups {
            let Some(id) = g["id"].as_str() else { continue };
            let relay = match g["server"].as_str() {
                Some(server) => match servers::get(&self.store, server).await {
                    Ok(Some(row)) => row.relay_url,
                    // Not a server of mine (yet): the snapshot brings it first.
                    _ => continue,
                },
                None => String::new(),
            };
            let outcome = {
                let lock = self.groups.lock_of(id).await;
                let _guard = lock.lock().await;
                // Whose `create` the row takes, when the snapshot says.
                let creator = g["creator"].as_str().and_then(PubKey::parse);
                self.groups.await_journal(&me, id, &relay, vec![], None, creator.as_ref()).await
            };
            match outcome {
                Ok(o) => {
                    changed |= o.resubscribe;
                    if let Err(e) = self.apply(Outcome { resubscribe: false, ..o }).await {
                        eprintln!("messenger groups: {e}");
                    }
                }
                Err(e) => eprintln!("messenger groups: a group of my snapshot was not taken up: {e}"),
            }
        }
        if changed {
            self.resubscribe().await;
            self.archive.wake();
        }
    }

    /// Listen to the groups I am in; ask for the history of those that
    /// are new to this session.
    pub(crate) fn resubscribe(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(self.resubscribe_inner())
    }

    async fn resubscribe_inner(&self) {
        if self.groups.signer().is_none() {
            return;
        }
        let ids = match self.groups.watched().await {
            Ok(ids) => ids,
            Err(e) => {
                eprintln!("messenger groups: {e}");
                return;
            }
        };
        let pool = self.relays.pool().await;
        // One subscription per server my groups live on, each to that
        // server alone; a server none of them lives on any more is no
        // longer listened to.
        let parts = self.by_server(&ids).await;
        let gone: Vec<String> = {
            let now: HashSet<String> = parts.keys().flatten().cloned().collect();
            let mut listened = self.listened.lock().await;
            let gone = listened.difference(&now).cloned().collect();
            *listened = now;
            gone
        };
        for server in gone {
            let _ = pool.send(Outbound::Unsubscribe { id: SubId(scopes::sub_id(filters::SUB_GROUPS, Some(&server))) }).await;
            let _ = pool.send(Outbound::Unsubscribe { id: SubId(scopes::sub_id(SUB_GROUP_PROFILES, Some(&server))) }).await;
        }
        if !parts.contains_key(&None) {
            let _ = pool.send(Outbound::Unsubscribe { id: SubId(filters::SUB_GROUPS.into()) }).await;
        }
        if ids.is_empty() {
            return;
        }
        // Live only (`filters::group_live`, `limit: 0`): what a relay holds
        // is the history's, asked below after these went out.
        let at = SystemClock.now().secs();
        let since = Timestamp(at - filters::GROUP_LIVE_MARGIN_SECS);
        let mut sent = Vec::new();
        for (server, part) in &parts {
            match pool
                .send(Outbound::Subscribe {
                    id: SubId(scopes::sub_id(filters::SUB_GROUPS, server.as_deref())),
                    filter: filters::group_live(part, since),
                    scope: scopes::of_server(server.as_deref()),
                })
                .await
            {
                Ok(_) => sent.push(server.clone()),
                Err(e) => eprintln!("messenger groups: subscription failed: {e}"),
            }
        }
        self.follow_members().await;

        // A group I stopped listening to has missed things: when I listen
        // again (a lifted ban, a second join), all its history is asked anew.
        self.covered.lock().await.retain(|g| ids.contains(g));
        let (fresh, listened): (Vec<String>, Vec<String>) = {
            let mut synced = self.synced.lock().await;
            synced.retain(|g| ids.contains(g));
            ids.into_iter().partition(|g| synced.insert(g.clone()))
        };
        // After the subscriptions above went out, so that what a relay
        // takes between the two is either stored when the history reads or
        // comes live.
        self.want_history(fresh);
        // The groups whose history is not asked now were listened to
        // before: their subscription was closed and sent anew above, and
        // what a relay took between the two came on neither, nor is it
        // replayed. The few minutes around are asked of each server whose
        // subscription went out.
        let listened: HashSet<String> = listened.into_iter().collect();
        for (server, part) in parts {
            let part: Vec<String> = part.into_iter().filter(|g| listened.contains(g)).collect();
            if part.is_empty() || !sent.contains(&server) {
                continue;
            }
            let (store, pool) = (self.store.clone(), pool.clone());
            tokio::spawn(async move {
                let scope = scopes::of_server(server.as_deref());
                match request_since(&store, pool.as_ref(), scope, &part, Some(at - filters::GROUP_LIVE_MARGIN_SECS)).await {
                    Ok(Answered::Whole) => {}
                    Ok(_) => eprintln!("messenger groups: the moment of a subscription sent anew was not asked of every relay; the next catch-up asks it"),
                    Err(e) => eprintln!("messenger groups: the moment of a subscription sent anew was not asked: {e}"),
                }
            });
        }
    }

    /// Ask for the history of `ids` (how far back: `plan`): at once when no
    /// run is under way, else in the one run after it, which takes every
    /// group asked for meanwhile.
    fn want_history(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let start = {
            let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
            h.wanted.extend(ids);
            !std::mem::replace(&mut h.running, true)
        };
        if start {
            let this = self.clone();
            tokio::spawn(async move { this.run_histories().await });
        }
    }

    /// The one runner of the history: what is wanted, run after run, until
    /// nothing is. The end is decided under the lock that `want_history`
    /// adds under, so an ask is either taken by this runner or starts the
    /// next one.
    async fn run_histories(&self) {
        let mut runner = Runner { histories: self.histories.clone(), done: false };
        loop {
            let ids: Vec<String> = {
                let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
                if h.wanted.is_empty() {
                    h.running = false;
                    runner.done = true;
                    return;
                }
                let mut ids: Vec<String> = std::mem::take(&mut h.wanted).into_iter().collect();
                ids.sort();
                ids
            };
            self.history(ids).await;
        }
    }

    /// How far back the history of each of `ids` is asked, by the server
    /// each lives on, the groups of one server and one `since` together:
    /// - a server with a cursor: a group whose past this session holds up
    ///   to it (`covered`) and that has a log, from the cursor less
    ///   `GROUP_LIVE_MARGIN_SECS` (group events carry their real time) and
    ///   less `LATE_SECS` (a sender's outbox delivers an event late under
    ///   its first time: one that reached a relay while this device was
    ///   between two sockets is inside the window; by Negentropy the wider
    ///   window costs the ids it holds, not the events); any other group,
    ///   all of it (`None`);
    /// - a server without one (its first catch-up ever): each group from
    ///   the archive's mark of it once the archive restored its newest
    ///   months, or from the beginning (`crate::archive`, plan §4.4
    ///   step 3) — a `since` all the same, so that the cursor starts with
    ///   the first answer.
    async fn plan(&self, ids: &[String]) -> HistoryPlan {
        let covered = self.covered.lock().await.clone();
        let mut runs = Vec::new();
        for (server, part) in self.by_server(ids).await {
            let key = cursors::of_server(server.as_deref());
            let cursor = cursors::get(&self.store, filters::CURSOR_GROUPS, key).await.ok().flatten();
            let mut by_since: BTreeMap<Option<i64>, Vec<String>> = BTreeMap::new();
            match cursor {
                Some(cursor) => {
                    for g in part {
                        let held = covered.contains(&g) && self.has_log(&g).await;
                        let since = held.then_some(group_since(cursor));
                        by_since.entry(since).or_default().push(g);
                    }
                }
                None => {
                    self.archive.wait_restored().await;
                    for g in part {
                        let since = self
                            .archive
                            .since_without_cursor(&ArchiveScope::Group { id: g.clone() }, filters::GROUP_LIVE_MARGIN_SECS, SystemClock.now())
                            .await;
                        by_since.entry(Some(since)).or_default().push(g);
                    }
                }
            }
            runs.extend(by_since.into_iter().map(|(since, part)| (server.clone(), since, part)));
        }
        runs
    }

    /// One more run in a row of `part` that a relay asked did not answer:
    /// the tries so far, or `None` when this was the last of
    /// `session::PARTIAL_TRIES` (the count then starts again).
    fn partial_once_more(&self, part: &[String]) -> Option<usize> {
        let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
        let mut tries = 0;
        for g in part {
            let n = h.partial.entry(g.clone()).or_insert(0);
            *n += 1;
            tries = tries.max(*n);
        }
        if tries < crate::session::PARTIAL_TRIES {
            return Some(tries);
        }
        for g in part {
            h.partial.remove(g);
        }
        None
    }

    fn partial_ended(&self, part: &[String]) {
        let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
        for g in part {
            h.partial.remove(g);
        }
    }

    /// `ids` asked again after `pause` (`want_history`, so in a run after
    /// the one under way, never beside it), while a session runs.
    fn history_again(&self, ids: Vec<String>, pause: Duration) {
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            if this.groups.signer().is_some() {
                this.want_history(ids);
            }
        });
    }

    /// Whether the group has a log here: an existence, not every operation
    /// read (it runs for every group on every run of the history).
    async fn has_log(&self, group_id: &str) -> bool {
        repo::has_ops(&self.store, group_id).await.unwrap_or(false)
    }

    /// Profiles of the people in my groups, so that they have names: those
    /// of the groups of each server asked of that server alone, so that the
    /// home set never hears who is in a group of a private server.
    async fn follow_members(&self) {
        let Some(me) = self.me() else { return };
        let mut parts: BTreeMap<Option<String>, Vec<PubKey>> = BTreeMap::new();
        for g in self.groups.list(&me).await.unwrap_or_default() {
            let authors = parts.entry(g.server_id.clone()).or_default();
            for m in g.members {
                if let Some(pk) = PubKey::parse(&m.pubkey) {
                    if !authors.contains(&pk) && authors.len() < MAX_PROFILE_AUTHORS {
                        authors.push(pk);
                    }
                }
            }
        }
        let pool = self.relays.pool().await;
        for (server, authors) in parts.into_iter().filter(|(_, a)| !a.is_empty()) {
            let _ = pool
                .send(Outbound::Subscribe {
                    id: SubId(scopes::sub_id(SUB_GROUP_PROFILES, server.as_deref())),
                    filter: filters::profiles(&authors),
                    scope: scopes::of_server(server.as_deref()),
                })
                .await;
        }
        self.follow_member_keys(&me).await;
    }

    /// The key records (kind 10390) of the members of my private groups:
    /// one subscription a server, a filter of its own (never merged into
    /// that of the profiles), at most `PQ_KEYS_AUTHORS_MAX` authors, the
    /// groups I manage first. What comes is kept by the handler of the
    /// key records and told to the groups (`Signal::PqKey`). A member past
    /// the cap is looked for when a key is sealed to them
    /// (`GroupPqBridge::ensure`).
    async fn follow_member_keys(&self, me: &PubKey) {
        let mut groups: Vec<GroupView> = self.groups.list(me).await.unwrap_or_default().into_iter().filter(|g| g.kind == "private" && g.membership == "joined").collect();
        groups.sort_by_key(|g| !matches!(g.my_role.as_deref(), Some("owner" | "admin")));
        let mut parts: BTreeMap<Option<String>, Vec<PubKey>> = BTreeMap::new();
        for g in groups {
            let authors = parts.entry(g.server_id.clone()).or_default();
            for m in g.members {
                if let Some(pk) = PubKey::parse(&m.pubkey) {
                    if !authors.contains(&pk) && authors.len() < filters::PQ_KEYS_AUTHORS_MAX {
                        authors.push(pk);
                    }
                }
            }
        }
        let pool = self.relays.pool().await;
        let gone: Vec<Option<String>> = {
            let now: HashSet<Option<String>> = parts.iter().filter(|(_, a)| !a.is_empty()).map(|(s, _)| s.clone()).collect();
            let mut followed = self.pq_followed.lock().await;
            let gone = followed.difference(&now).cloned().collect();
            *followed = now;
            gone
        };
        for server in gone {
            let _ = pool.send(Outbound::Unsubscribe { id: SubId(scopes::sub_id(SUB_GROUP_PQ_KEYS, server.as_deref())) }).await;
        }
        for (server, authors) in parts.into_iter().filter(|(_, a)| !a.is_empty()) {
            let _ = pool
                .send(Outbound::Subscribe {
                    id: SubId(scopes::sub_id(SUB_GROUP_PQ_KEYS, server.as_deref())),
                    filter: filters::pq_keys(&authors),
                    scope: scopes::of_server(server.as_deref()),
                })
                .await;
        }
    }

    /// Somebody came into a group of mine or went out of one
    /// (`Signal::Members`): a moment later the profiles and the key
    /// records of the members are followed as they now are.
    pub(crate) fn members_changed(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            if std::mem::replace(&mut *this.following.lock().await, true) {
                return;
            }
            tokio::time::sleep(PQ_NEWS_SETTLE).await;
            *this.following.lock().await = false;
            if this.groups.signer().is_some() {
                this.follow_members().await;
            }
        });
    }

    /// A key of the group is missing on this device (`Signal::Keys`):
    /// `KEY_REQUEST_AFTER` later, when it still is, the members who hold
    /// it are asked (`GroupService::request_keys`, which decides how
    /// often anything goes out and keeps that with the group). One wait
    /// per group at a time; the group stirring again starts the next.
    pub(crate) fn keys_wanted(&self, group_id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            if !this.keying.lock().await.insert(group_id.clone()) {
                return;
            }
            tokio::time::sleep(KEY_REQUEST_AFTER).await;
            this.keying.lock().await.remove(&group_id);
            let Some(keys) = this.groups.signer() else { return };
            if !this.wait_for_relay().await {
                return;
            }
            let lock = this.groups.lock_of(&group_id).await;
            let outcome = {
                let _guard = lock.lock().await;
                this.groups.request_keys(&keys, &group_id).await
            };
            match outcome {
                // The asking itself tells nothing more to ask for.
                Ok(o) => {
                    if let Err(e) = this.apply(Outcome { keys: vec![], ..o }).await {
                        eprintln!("messenger groups: a key of a group not asked for: {e}");
                    }
                }
                Err(e) => eprintln!("messenger groups: a key of a group not asked for: {e}"),
            }
        });
    }

    /// The key record of `author` came and is not the one seen before
    /// (`Signal::PqKey`): a moment later, with whatever others came
    /// meanwhile, the private groups they are in look at their mark again
    /// (`pq_look`).
    pub(crate) fn pq_key_heard(&self, author: PubKey) {
        let this = self.clone();
        tokio::spawn(async move {
            {
                let mut news = this.pq_news.lock().await;
                news.0.insert(author);
                if std::mem::replace(&mut news.1, true) {
                    return;
                }
            }
            tokio::time::sleep(PQ_NEWS_SETTLE).await;
            let authors: Vec<PubKey> = {
                let mut news = this.pq_news.lock().await;
                news.1 = false;
                news.0.drain().collect()
            };
            let groups = this.groups.groups_with(&authors).await.unwrap_or_default();
            this.pq_look(groups).await;
        });
    }

    /// The secret of this device changed (installed by another device of
    /// the account, made anew, gone): every group looks again — the
    /// envelopes kept for the secret are opened, and the pages of them
    /// are no longer waited for.
    async fn pq_secret_changed(&self) {
        let ids = self.groups.watched().await.unwrap_or_default();
        self.pq_look(ids).await;
    }

    /// A round of retry of what was kept because the secret did not read
    /// (`GroupService::pq_retry_round`): the groups that keep an envelope
    /// alone are looked at again. A round whose look could not run (the
    /// list of groups or a look failed) is owed again.
    async fn pq_retry_kept(&self) {
        let watched = match self.groups.watched().await {
            Ok(watched) => watched,
            Err(e) => {
                eprintln!("messenger groups: the groups that keep an envelope not looked at: {e}");
                self.groups.pq_retry_owed();
                return;
            }
        };
        let mut kept = Vec::new();
        for g in watched {
            if self.groups.holds_kept(&g).await {
                kept.push(g);
            }
        }
        if !self.pq_look(kept).await {
            self.groups.pq_retry_owed();
        }
    }

    /// The pass of `at` (`messenger_groups::vault::vault_step`): every
    /// group here marks its current key exposed when it was announced at
    /// or before `at` (`GroupService::pq_vault_closed`, under the group's
    /// lock; each group once for `at`). Whether every group was looked at
    /// (one that failed is looked at by the pass made again at the next
    /// note), and the groups that marked one: they are to look at their
    /// mark again ([`Self::pq_look_soon`]).
    pub(crate) async fn pq_vault_pass(&self, at: i64) -> (bool, Vec<String>) {
        let ids = match self.groups.watched().await {
            Ok(ids) => ids,
            Err(e) => {
                eprintln!("messenger groups: the keys that sat in the sync vault not marked: {e}");
                return (false, Vec::new());
            }
        };
        let mut all = true;
        let mut marked = Vec::new();
        for g in ids {
            let lock = self.groups.lock_of(&g).await;
            let done = {
                let _guard = lock.lock().await;
                self.groups.pq_vault_closed(&g, at).await
            };
            match done {
                Ok(true) => marked.push(g),
                Ok(false) => {}
                Err(e) => {
                    all = false;
                    eprintln!("messenger groups: the key of a group that sat in the sync vault not marked: {e}");
                }
            }
        }
        (all, marked)
    }

    /// [`Self::pq_look`] of `groups` (`None`: every group here) in a task
    /// of its own: a manager's device brings a new key, a member's device
    /// asks for one (`group.key.exposed`).
    pub(crate) fn pq_look_soon(&self, groups: Option<Vec<String>>) {
        let this = self.clone();
        tokio::spawn(async move {
            let groups = match groups {
                Some(groups) => groups,
                None => this.groups.watched().await.unwrap_or_default(),
            };
            this.pq_look(groups).await;
        });
    }

    /// `GroupService::pq_refresh` of each of `groups` under its lock, and
    /// what it leads to. Whether no look failed (without a session none
    /// is made: its start looks at every group).
    async fn pq_look(&self, groups: Vec<String>) -> bool {
        let Some(keys) = self.groups.signer() else {
            return true;
        };
        let mut ran = true;
        for g in groups {
            let lock = self.groups.lock_of(&g).await;
            let outcome = {
                let _guard = lock.lock().await;
                self.groups.pq_refresh(&keys, &g).await
            };
            match outcome {
                Ok(o) => {
                    if let Err(e) = self.apply(o).await {
                        eprintln!("messenger groups: {e}");
                    }
                }
                Err(e) => {
                    ran = false;
                    eprintln!("messenger groups: the protection of a group not looked at: {e}")
                }
            }
        }
        ran
    }

    async fn wait_for_relay(&self) -> bool {
        let pool = self.relays.pool().await;
        let deadline = tokio::time::Instant::now() + WAIT_FOR_RELAY;
        loop {
            let connected = pool.status().await.relays.iter().any(|r| r.state == RelayState::Connected);
            if connected && !pool.is_silent() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// One run of the history (`run_histories`): fetch what the relays
    /// hold for these groups since where `plan` says, then look after the
    /// keys of the groups I manage.
    async fn history(&self, ids: Vec<String>) {
        #[cfg(test)]
        {
            let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
            h.inside += 1;
            h.peak = h.peak.max(h.inside);
        }
        self.history_run(ids).await;
        #[cfg(test)]
        {
            self.histories.lock().unwrap_or_else(|p| p.into_inner()).inside -= 1;
        }
    }

    async fn history_run(&self, ids: Vec<String>) {
        if !self.wait_for_relay().await {
            // Not asked: the next session (or reconnect) tries again.
            let mut synced = self.synced.lock().await;
            for g in &ids {
                synced.remove(g);
            }
            return;
        }
        let started = SystemClock.now().secs();
        let pool = self.relays.pool().await;
        let plan = self.plan(&ids).await;
        #[cfg(test)]
        self.histories.lock().unwrap_or_else(|p| p.into_inner()).runs.push(plan.clone());
        // Each server for its own groups, with a cursor of its own.
        let mut asked = Vec::new();
        for (server, since, part) in plan {
            let asked_of = request_since(&self.store, pool.as_ref(), scopes::of_server(server.as_deref()), &part, since).await;
            let answered = match asked_of {
                Ok(Answered::Whole) => {
                    self.partial_ended(&part);
                    true
                }
                // A relay asked did not answer: what only it holds may be
                // missing. While tries remain, the cursor stays, the groups
                // are not taken as held up to it, and they are asked again
                // after a pause, in a run of their own; the last try is
                // taken as done.
                Ok(Answered::Partial) => match self.partial_once_more(&part) {
                    Some(tries) => {
                        eprintln!("messenger groups: a relay did not answer the history (try {tries} of {}); asked again", crate::session::PARTIAL_TRIES);
                        self.history_again(part.clone(), PARTIAL_AGAIN[(tries - 1).min(PARTIAL_AGAIN.len() - 1)]);
                        asked.extend(part);
                        continue;
                    }
                    None => {
                        eprintln!("messenger groups: a relay did not answer the history {} times in a row; taken as done", crate::session::PARTIAL_TRIES);
                        true
                    }
                },
                // The pool's catch-up again, on its backoff: the beat calls
                // `resync` when it is due.
                Ok(Answered::No) => {
                    pool.want_resync("groups: no relay answered");
                    false
                }
                Err(e) => {
                    eprintln!("messenger groups: history not fetched: {e}");
                    false
                }
            };
            if answered {
                if since.is_some() {
                    let key = cursors::of_server(server.as_deref());
                    let _ = cursors::advance(&self.store, filters::CURSOR_GROUPS, key, started).await;
                }
                self.covered.lock().await.extend(part.iter().cloned());
                asked.extend(part);
            } else {
                // No relay answered: nothing came, the cursor stays, and
                // the groups are asked again by the pool's resync (or when
                // the session listens anew), from the same place: a group
                // held up to the cursor stays held up to it.
                let mut synced = self.synced.lock().await;
                for g in &part {
                    synced.remove(g);
                }
            }
        }
        if asked.is_empty() {
            return;
        }
        tokio::time::sleep(SETTLE_AFTER_SYNC).await;
        for g in &asked {
            self.maintain_now(g).await;
            self.heal_journal(g).await;
            // What the catch-up left the journal waiting for.
            if !self.groups.journal_missing(g).await.unwrap_or_default().is_empty() {
                self.journal_gap(g.clone());
            }
        }
        // What an earlier session put off out of the gate and lost with
        // the process, once the history of its group was read: the session
        // has its signer and a relay (the reviews of the branch, F1 and 5).
        // A history asked again (a relay that came back, the next session)
        // sweeps again what is still marked.
        self.honour_accepted(&asked).await;
    }

    /// A group made before the journal had its own kind has its journal on
    /// the relay as kind 9 only, which the relay deletes by its term: a
    /// newcomer by the link finds no `create`. After the catch-up of the
    /// group, a manager whose journal is not all inside the events of
    /// `KIND_GROUP_JOURNAL` stored here (from the relay, or echoes of my
    /// own) asks the relay for the journal of the group under its kind
    /// first (a device that got its journal by a welcome never fetched
    /// that), and when it is still not all there, publishes the whole
    /// journal anew under that kind (`GroupService::journal_heal`): one
    /// Leave of today under the kind proves nothing of the `create` (audit
    /// §3.1). Once a session, and once for a journal of a given size: the
    /// latch (`groups.journal_published.<id>`) says how many operations
    /// were seen whole or published, and is written only then. A second
    /// manager that never heard the first one's copy (it came after its own
    /// check) sends a copy of its own: the journal is idempotent, the bytes
    /// are borne.
    async fn heal_journal(&self, group_id: &str) {
        if self.groups.signer().is_none() || !self.healed.lock().await.insert(group_id.to_string()) {
            return;
        }
        let latch = settings::get(&self.store, &journal_published_key(group_id)).await.ok().flatten();
        if let Some(latch) = &latch {
            let ops = repo::ops(&self.store, group_id).await.map(|v| v.len()).unwrap_or(0);
            if *latch == journal_published_value(ops) {
                return;
            }
        }
        let heal = match self.journal_heal(group_id).await {
            Some(heal) if !heal.publish.is_empty() => {
                // What the relay holds under the kind and this device has
                // not stored: asked for, then looked at again. A relay that
                // did not answer says nothing: the next session tries.
                let scope = match scopes::server_of_group(&self.store, group_id).await {
                    Ok(server) => scopes::of_server(server.as_deref()),
                    Err(_) => return,
                };
                let pool = self.relays.pool().await;
                match request_journal(&self.store, pool.as_ref(), scope, group_id).await {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        eprintln!("messenger groups: the journal of a group not asked for: {e}");
                        return;
                    }
                }
                settle_journal(&self.store, group_id).await;
                match self.journal_heal(group_id).await {
                    Some(heal) => heal,
                    None => return,
                }
            }
            Some(heal) => heal,
            // Not mine to decide (no manager here, no key): looked at again
            // in the next session.
            None => return,
        };
        if !heal.publish.is_empty() {
            eprintln!("messenger groups: the journal of a group is published anew: {} of {} operation(s) not under its kind", heal.missing, heal.ops);
            if let Err(e) = self.apply(Outcome { publish: heal.publish, ..Default::default() }).await {
                eprintln!("messenger groups: journal not published anew: {e}");
                return;
            }
        }
        let _ = settings::set(&self.store, &journal_published_key(group_id), &journal_published_value(heal.ops)).await;
    }

    /// `GroupService::journal_heal` under the group's lock.
    async fn journal_heal(&self, group_id: &str) -> Option<messenger_groups::JournalHeal> {
        let keys = self.groups.signer()?;
        let lock = self.groups.lock_of(group_id).await;
        let _guard = lock.lock().await;
        match self.groups.journal_heal(&keys, group_id).await {
            Ok(heal) => heal,
            Err(e) => {
                eprintln!("messenger groups: journal not published anew: {e}");
                None
            }
        }
    }

    /// The journal of `group_id` waits for operations that never came
    /// (`Signal::JournalGap`): a moment later, when it still does, the
    /// relay is asked for the journal of the group under its kind, all of
    /// it that this device lacks (`request_journal`); each missing
    /// operation once in `GAP_ASK_AGAIN`. What comes goes the usual way,
    /// and what waited on it (the operation on top, the words of whoever it
    /// let in) is taken then (`drain`).
    pub(crate) fn journal_gap(&self, group_id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            if !this.gaps.lock().await.insert(group_id.clone()) {
                return;
            }
            tokio::time::sleep(GAP_SETTLE).await;
            this.gaps.lock().await.remove(&group_id);
            this.ask_journal(&group_id).await;
        });
    }

    /// This device is to take a key of the group from a page of envelopes
    /// it has not got (`Signal::Pages`, `GroupService::pages_wanted`): the
    /// group's relay is asked for the page by its id, soon and then at
    /// growing intervals (`PAGE_ASK_AFTER`) for as long as the page is
    /// still waited for, later once in `PAGE_ASK_AGAIN` at most. What
    /// comes goes the usual way (`GroupService::on_event`), and what
    /// waited for the key is taken then. One round per group at a time;
    /// which pages are waited for is read from the journal each time, so
    /// nothing of it is lost with the session.
    pub(crate) fn pages_wanted(&self, group_id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            if !this.paging.lock().await.insert(group_id.clone()) {
                return;
            }
            for wait in PAGE_ASK_AFTER {
                tokio::time::sleep(wait).await;
                if !this.ask_pages(&group_id).await {
                    break;
                }
            }
            this.paging.lock().await.remove(&group_id);
        });
    }

    /// One ask for the pages the group waits for now. Whether any of them
    /// is still within its first asks, so that the round goes on.
    async fn ask_pages(&self, group_id: &str) -> bool {
        let wanted = {
            let lock = self.groups.lock_of(group_id).await;
            let _guard = lock.lock().await;
            self.groups.pages_wanted(group_id).await.unwrap_or_default()
        };
        let now = tokio::time::Instant::now();
        let due: Vec<String> = {
            let asked = self.asked_pages.lock().await;
            wanted
                .into_iter()
                .filter(|id| asked.get(id).is_none_or(|(times, at)| *times < PAGE_ASK_AFTER.len() || now.duration_since(*at) >= PAGE_ASK_AGAIN))
                .collect()
        };
        if due.is_empty() || !self.wait_for_relay().await {
            return false;
        }
        let scope = match scopes::server_of_group(&self.store, group_id).await {
            Ok(server) => scopes::of_server(server.as_deref()),
            Err(_) => return false,
        };
        let pool = self.relays.pool().await;
        match request_pages(pool.as_ref(), scope, &due).await {
            Ok(true) => {}
            // Nobody answered: nothing is counted, the next stir of the
            // group asks again.
            Ok(false) => return false,
            Err(e) => {
                eprintln!("messenger groups: a page of key envelopes not asked for: {e}");
                return false;
            }
        }
        let mut asked = self.asked_pages.lock().await;
        if asked.len() >= PAGE_IDS_MAX {
            asked.retain(|_, (_, at)| now.duration_since(*at) < PAGE_ASK_AGAIN);
        }
        let mut more = false;
        for id in due {
            if asked.len() >= PAGE_IDS_MAX && !asked.contains_key(&id) {
                continue;
            }
            let entry = asked.entry(id).or_insert((0, now));
            *entry = (entry.0 + 1, now);
            more |= entry.0 < PAGE_ASK_AFTER.len();
        }
        more
    }

    async fn ask_journal(&self, group_id: &str) {
        if self.groups.signer().is_none() {
            return;
        }
        let missing = self.groups.journal_missing(group_id).await.unwrap_or_default();
        let now = tokio::time::Instant::now();
        let due: Vec<String> = {
            let asked = self.asked.lock().await;
            missing.into_iter().filter(|id| asked.get(id).is_none_or(|at| now.duration_since(*at) >= GAP_ASK_AGAIN)).collect()
        };
        let recently = self.asked_groups.lock().await.get(group_id).is_some_and(|at| now.duration_since(*at) < GAP_GROUP_EVERY);
        if due.is_empty() || recently || !self.wait_for_relay().await {
            return;
        }
        let scope = match scopes::server_of_group(&self.store, group_id).await {
            Ok(server) => scopes::of_server(server.as_deref()),
            Err(_) => return,
        };
        let pool = self.relays.pool().await;
        match request_journal(&self.store, pool.as_ref(), scope, group_id).await {
            Ok(true) => {}
            // Nobody answered: nothing is marked, the next gap asks again.
            Ok(false) => return,
            Err(e) => {
                eprintln!("messenger groups: the journal of a group not asked for: {e}");
                return;
            }
        }
        {
            let mut groups = self.asked_groups.lock().await;
            groups.retain(|_, at| now.duration_since(*at) < GAP_GROUP_EVERY);
            groups.insert(group_id.to_string(), now);
        }
        {
            let mut asked = self.asked.lock().await;
            asked.retain(|_, at| now.duration_since(*at) < GAP_ASK_AGAIN);
            for id in &due {
                if asked.len() >= GAP_IDS_MAX {
                    break;
                }
                asked.insert(id.clone(), now);
            }
        }
        // What the relay sent is read on the stream: a while later, what is
        // still missing is not on the relay under the journal's kind. A
        // manager holds the journal whole; asking one is left for later
        // (the backend audit of 2026-12 §3.2).
        settle_journal(&self.store, group_id).await;
        let still = self.groups.journal_missing(group_id).await.unwrap_or_default();
        let left = due.iter().filter(|id| still.contains(id)).count();
        if left > 0 {
            eprintln!("messenger groups: {left} operation(s) of a group's journal are not on its relay");
        }
    }

    /// «Load earlier»: one window of the group's past, the newest `limit`
    /// events up to `before`, from the relays. How many of them this
    /// device did not have. A bound the relays twice had nothing under is
    /// not asked again (the UI stops offering it after the same two
    /// answers); a new join forgets that (`group_forget`). A window no
    /// relay answered is an error and no miss.
    pub(crate) async fn history_before(&self, group_id: &str, before: i64, limit: u32) -> Result<u32> {
        if self.groups.signer().is_none() {
            return Err(MessengerError::NotLoggedIn);
        }
        if repo::get(&self.store, group_id).await?.is_none() {
            return Err(MessengerError::Invalid("group_unknown".into()));
        }
        // Nothing of a closed group is asked for: it would not be taken.
        if self.groups.is_group_banned(group_id).await? {
            return Err(MessengerError::Invalid(messenger_groups::service::ERR_GROUP_BANNED.into()));
        }
        if let Some((bound, misses)) = oldest_fetched(&self.store, group_id).await {
            if misses >= WINDOW_MISSES_ENOUGH && before >= bound {
                return Ok(0);
            }
        }
        if !self.wait_for_relay().await {
            return Err(MessengerError::Transport("no relay connected".into()));
        }
        let pool = self.relays.pool().await;
        let scope = scopes::of_server(scopes::server_of_group(&self.store, group_id).await?.as_deref());
        let received = window_of_past(&self.store, pool.as_ref(), scope, group_id, before, limit).await?;
        self.maintain_now(group_id).await;
        Ok(received)
    }

    /// The pool's catch-up again (`RelayPool::resync_due`, by the beat):
    /// every group of mine listened to anew and its history asked again,
    /// from its server's cursor as at the start of the session (`plan`),
    /// in the one run after the run under way, if one is. A new call: the
    /// tries of a partial answer are counted afresh.
    pub(crate) async fn resync(&self) {
        self.synced.lock().await.clear();
        self.histories.lock().unwrap_or_else(|p| p.into_inner()).partial.clear();
        self.resubscribe().await;
    }

    /// A session began: listen, and catch up on what was missed.
    pub(crate) async fn session_started(&self) {
        self.synced.lock().await.clear();
        self.covered.lock().await.clear();
        // Asks of a session before are asked again below, for this one.
        {
            let mut h = self.histories.lock().unwrap_or_else(|p| p.into_inner());
            h.wanted.clear();
            h.partial.clear();
        }
        self.healed.lock().await.clear();
        // The keys of groups a removal took while the secrets were locked.
        if let Err(e) = self.groups.forget_gone().await {
            eprintln!("messenger groups: what the groups of a removed server left was not forgotten: {e}");
        }
        // Each server that comes from now on is taken up by `servers_changed`.
        *self.servers_known.lock().await = scopes::private_servers(&self.store).await.into_iter().collect();
        let ids = self.groups.watched().await.unwrap_or_default();
        // Each server by its own cursor; the home set's always, so that it
        // starts even before the first group.
        let mut parts = self.by_server(&ids).await;
        parts.entry(None).or_default();
        for (server, part) in parts {
            self.catch_up(server, part).await;
        }
        self.resubscribe().await;
    }

    /// The groups `ids` of one server are to be caught up by that server's
    /// cursor (the start of a session, a server that came or let this
    /// device in): with a cursor, those with a log are taken as held up to
    /// it, so `plan` asks them only what is newer, and the others, which
    /// joined since, get all of their history; without one, every group is
    /// asked from the archive's mark (`plan`). A server with neither a
    /// cursor nor a group starts its cursor now. The history itself is
    /// asked by `resubscribe`, after the subscriptions went out.
    async fn catch_up(&self, server: Option<String>, ids: Vec<String>) {
        let key = cursors::of_server(server.as_deref());
        let cursor = cursors::get(&self.store, filters::CURSOR_GROUPS, key).await.ok().flatten();
        match cursor {
            Some(_) => {
                for g in &ids {
                    let held = self.has_log(g).await;
                    let mut covered = self.covered.lock().await;
                    if held {
                        covered.insert(g.clone());
                    } else {
                        covered.remove(g);
                    }
                }
            }
            None if ids.is_empty() => {
                let _ = cursors::advance(&self.store, filters::CURSOR_GROUPS, key, SystemClock.now().secs()).await;
            }
            None => {}
        }
    }

    /// A key of `group_id` came into the lock box from the archive
    /// (`MessengerRuntime::group_secret_arrived`): what waited for it is
    /// opened under the group's lock, and what that did is carried out.
    pub(crate) async fn key_arrived(&self, group_id: &str, key_id: &str) -> Result<()> {
        let Some(keys) = self.groups.signer() else { return Ok(()) };
        let lock = self.groups.lock_of(group_id).await;
        let outcome = {
            let _guard = lock.lock().await;
            self.groups.key_arrived(&keys, group_id, key_id).await?
        };
        self.apply(outcome).await
    }

    async fn maintain_now(&self, group_id: &str) {
        let Some(keys) = self.groups.signer() else { return };
        let lock = self.groups.lock_of(group_id).await;
        let outcome = {
            let _guard = lock.lock().await;
            self.groups.maintain(&keys, group_id).await
        };
        match outcome {
            Ok(o) => {
                if let Err(e) = self.apply(o).await {
                    eprintln!("messenger groups: {e}");
                }
            }
            Err(e) => eprintln!("messenger groups: key care failed: {e}"),
        }
    }

    /// Before something of mine is sealed with the key of `group_id`: a
    /// key someone who left still knows is replaced first when I manage the
    /// group; otherwise the sealing refuses (`group_key_stale`). The caller
    /// holds the group's lock and seals under it.
    pub(crate) async fn renew_stale_key(&self, keys: &nostr::key::Keys, group_id: &str) -> Result<()> {
        let outcome = self.groups.renew_stale_key(keys, group_id).await?;
        self.apply(outcome).await
    }

    /// An accepted invitation taken under the gate of the ingress while
    /// no post-quantum key of the invited was held (`Signal::Admit`): let
    /// in from a task of its own, under the lock of the group, where the
    /// key is looked for first (`GroupService::admit_accepted`). Lost
    /// when the process stops before it runs.
    pub(crate) fn admit_later(&self, group_id: String, who: PubKey) {
        let slot = (group_id.clone(), who.as_hex().to_string());
        if !self.admitting.lock().unwrap().insert(slot.clone()) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.admit_now(&group_id, &who).await;
            this.admitting.lock().unwrap().remove(&slot);
        });
    }

    /// One put-off admission: a relay of the group first (bounded), then
    /// the admission under the lock of the group, what it made handed on,
    /// and only then its mark taken off (the second re-review of the
    /// branch, 1 and 6). Whatever fails keeps the mark for the next sweep;
    /// the key of the invited not asked yet is asked again here, after a
    /// gap that grows ([`ADMIT_AGAIN`] to [`ADMIT_AGAIN_MAX`]), for as long
    /// as the session and the mark last, so that the rule that counts a
    /// silent relay out of the answers can come into play (the fourth
    /// re-review of the branch, F2).
    async fn admit_now(&self, group_id: &str, who: &PubKey) {
        let mut gap = ADMIT_AGAIN;
        loop {
            let Some(keys) = self.groups.signer() else { return };
            let server = scopes::server_of_group(&self.store, group_id).await.ok().flatten();
            let pool = self.relays.pool().await;
            if tokio::time::timeout(WAIT_FOR_RELAY, pool.until_connected_in(&scopes::of_server(server.as_deref()))).await.is_err() {
                eprintln!("messenger groups: an accepted invitation waits for a relay of its group");
                return;
            }
            let lock = self.groups.lock_of(group_id).await;
            let outcome = {
                let _guard = lock.lock().await;
                self.groups.admit_accepted(&keys, group_id, who).await
            };
            match outcome {
                Ok(o) => match self.apply(o).await {
                    Ok(()) => {
                        if let Err(e) = self.groups.put_off_done(group_id, who).await {
                            eprintln!("messenger groups: the mark of an honoured invitation stays: {e}");
                        }
                    }
                    Err(e) => eprintln!("messenger groups: {e}"),
                },
                Err(MessengerError::Transport(e)) if e == messenger_groups::service::ERR_KEY_NOT_ASKED => {
                    let marked = settings::get(&self.store, &messenger_groups::service::GroupService::put_off_mark(group_id, who)).await;
                    if !matches!(marked, Ok(Some(_))) {
                        return;
                    }
                    tokio::time::sleep(gap).await;
                    gap = (gap * 2).min(ADMIT_AGAIN_MAX);
                    continue;
                }
                Err(e) => eprintln!("messenger groups: an accepted invitation could not be honoured: {e}"),
            }
            return;
        }
    }

    /// A key of the group waits for the word of the relays about
    /// somebody it is to go to (`Signal::Words`, `Outcome::waits`): the
    /// care of the key is called again after a gap that grows
    /// ([`WORDS_AGAIN`] to [`WORDS_AGAIN_MAX`]) for as long as the group
    /// says it still waits — it hands the key to whoever the word has
    /// come about and wants the word about the rest again
    /// (`GroupService::serve_owed`). One such wait a group at a time; the
    /// word itself coming (`pq.peer_word`, a key record) calls the care
    /// at once, beside this. Lost with the process: the start of a
    /// session looks at every group.
    ///
    /// A signal that comes while the wait of the group runs is kept, not
    /// dropped (the flag of `wording`): the look that is under way may
    /// have been made before what the signal tells of — a key owed since,
    /// a request that came — and would end the wait without it. The flag
    /// is taken down as a look begins, and a wait that would end with it
    /// up goes round once more, from the first gap.
    pub(crate) fn words_waited(&self, group_id: String) {
        {
            let mut wording = self.wording.lock().unwrap();
            if let Some(told) = wording.get_mut(&group_id) {
                *told = true;
                return;
            }
            wording.insert(group_id.clone(), false);
        }
        let this = self.clone();
        tokio::spawn(async move {
            let mut gap = WORDS_AGAIN;
            loop {
                tokio::time::sleep(gap).await;
                gap = (gap * 2).min(WORDS_AGAIN_MAX);
                if let Some(told) = this.wording.lock().unwrap().get_mut(&group_id) {
                    *told = false;
                }
                let Some(keys) = this.groups.signer() else { break };
                let lock = this.groups.lock_of(&group_id).await;
                let outcome = {
                    let _guard = lock.lock().await;
                    this.groups.maintain(&keys, &group_id).await
                };
                let again = match outcome {
                    Ok(mut o) => {
                        let again = std::mem::take(&mut o.waits).contains(&group_id);
                        if let Err(e) = this.apply(o).await {
                            eprintln!("messenger groups: {e}");
                        }
                        again
                    }
                    Err(e) => {
                        eprintln!("messenger groups: a key that waits for the word of the relays was not looked at: {e}");
                        break;
                    }
                };
                if again {
                    continue;
                }
                // Nothing waits by this look. Told meanwhile: once more;
                // else the wait ends, in one step with the check, so that
                // a signal after it starts a wait of its own.
                let mut wording = this.wording.lock().unwrap();
                if wording.get(&group_id) == Some(&true) {
                    gap = WORDS_AGAIN;
                    continue;
                }
                wording.remove(&group_id);
                return;
            }
            this.wording.lock().unwrap().remove(&group_id);
        });
    }

    /// The accepted invitations of `groups` put off out of the gate and
    /// still to be honoured here (`GroupService::accepted_waiting`), each
    /// let in as then (the second review of task 5б, E).
    async fn honour_accepted(&self, groups: &[String]) {
        let Some(keys) = self.groups.signer() else { return };
        match self.groups.accepted_waiting(&keys).await {
            Ok(waiting) => {
                for (g, who) in waiting.into_iter().filter(|(g, _)| groups.contains(g)) {
                    self.admit_later(g, who);
                }
            }
            Err(e) => eprintln!("messenger groups: the accepted invitations not looked at: {e}"),
        }
    }

    /// Several managers may be online; the owner goes first and the
    /// others a little later, when there is most likely nothing left to do.
    pub(crate) fn maintain_later(&self, group_id: String) {
        let this = self.clone();
        tokio::spawn(async move {
            let owner = match (this.me(), repo::get(&this.store, &group_id).await) {
                (Some(me), Ok(Some(row))) => row.owner == me.as_hex(),
                _ => false,
            };
            let mut jitter = [0u8; 2];
            let _ = getrandom::fill(&mut jitter);
            let wait = if owner { 300 } else { 2_000 + u64::from(u16::from_le_bytes(jitter)) % 6_000 };
            tokio::time::sleep(Duration::from_millis(wait)).await;
            this.maintain_now(&group_id).await;
        });
    }

    /// What the handlers ask for, and the list of my private servers
    /// followed for as long as the runtime runs (`servers_changed`): a
    /// server put in or taken from the snapshot mid-session is heard for
    /// groups too, one removed lets go of them.
    pub(crate) async fn run(self, mut signals: mpsc::UnboundedReceiver<Signal>) {
        let mut told = self.ui.subscribe();
        let mut open = true;
        let mut secret_tick = tokio::time::interval(PQ_SECRET_TICK);
        secret_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut secret_seen = self.groups.pq_secret_changes();
        // From 0, not a look at the round: a look hands out a round owed,
        // and one owed before the loop is to be tried in it.
        let mut retry_seen = 0;
        loop {
            tokio::select! {
                s = signals.recv() => match s {
                    Some(Signal::Resubscribe) => self.resubscribe().await,
                    Some(Signal::Maintain(g)) => self.maintain_later(g),
                    Some(Signal::JournalGap(g)) => self.journal_gap(g),
                    Some(Signal::Pages(g)) => self.pages_wanted(g),
                    Some(Signal::Keys(g)) => self.keys_wanted(g),
                    Some(Signal::PqKey(author)) => self.pq_key_heard(author),
                    Some(Signal::Members) => self.members_changed(),
                    Some(Signal::Admit(g, who)) => self.admit_later(g, who),
                    Some(Signal::Words(g)) => self.words_waited(g),
                    Some(Signal::Note(n)) => eprintln!("messenger groups: {n}"),
                    None => return,
                },
                _ = secret_tick.tick() => {
                    let now = self.groups.pq_secret_changes();
                    let retry = self.groups.pq_retry_round();
                    if now != secret_seen {
                        // Every group is looked at: the kept ones among them.
                        (secret_seen, retry_seen) = (now, retry);
                        let this = self.clone();
                        tokio::spawn(async move { this.pq_secret_changed().await });
                    } else if retry != retry_seen {
                        retry_seen = retry;
                        let this = self.clone();
                        tokio::spawn(async move { this.pq_retry_kept().await });
                    }
                },
                ev = told.recv(), if open => match ev {
                    Ok(ev) if ev.name == crate::private::UI_EVENT_SERVERS_UPDATED => self.servers_changed().await,
                    Ok(ev) if ev.name == messenger_dm::snapshot::UI_EVENT_GROUPS_FORGOTTEN => self.groups_forgotten().await,
                    Ok(ev) if ev.name == messenger_dm::snapshot::UI_EVENT_GROUPS_WANTED => self.groups_wanted(&ev.payload).await,
                    // The word of the relays about somebody came (a key,
                    // or that they have none): the groups they are in
                    // look again, and a key that waited for it is handed
                    // over (`GroupService::pq_refresh`, `serve_owed`).
                    Ok(ev) if ev.name == crate::pqkeys::UI_EVENT_PQ_PEER_WORD => {
                        if let Some(peer) = ev.payload["peer"].as_str().and_then(PubKey::parse) {
                            self.pq_key_heard(peer);
                        }
                    }
                    Ok(_) => {}
                    // Missed events may have been one of them.
                    Err(broadcast::error::RecvError::Lagged(_)) => self.servers_changed().await,
                    Err(broadcast::error::RecvError::Closed) => open = false,
                },
            }
        }
    }
}

impl MessengerRuntime {
    pub fn groups(&self) -> &GroupService {
        &self.group_driver.groups
    }

    /// Where a new group lives (internal/messenger-wire.md, «Группы на
    /// сервере»): a write relay of the home set, or the relay of the private
    /// server `server` (`server_unknown` for one this device does not have),
    /// whose group it is from then on: everything of it goes there alone.
    async fn group_relay(&self, server: Option<&str>) -> Result<RelayUrl> {
        if let Some(id) = server {
            let row = servers::get(&self.store, id)
                .await?
                .filter(|s| s.is_private())
                .ok_or_else(|| MessengerError::Invalid(messenger_groups::service::ERR_SERVER_UNKNOWN.into()))?;
            return RelayUrl::parse(&row.relay_url).ok_or_else(|| MessengerError::Invalid("group_no_relay".into()));
        }
        self.relays
            .enabled_of(None)
            .await?
            .into_iter()
            .filter(|r| r.write)
            .find_map(|r| RelayUrl::parse(&r.url))
            .ok_or_else(|| MessengerError::Invalid("group_no_relay".into()))
    }

    // ─── Chats of every kind ────────────────────────────────────────────────

    async fn with_group(&self, mut chat: ChatView) -> Result<ChatView> {
        if let Some(id) = chat.id.strip_prefix("group:") {
            if let Some(g) = repo::get(&self.store, id).await? {
                chat.title = g.name;
                chat.picture = Some(g.picture).filter(|p| !p.is_empty());
                chat.mode = "group".into();
                // A group the network closes keeps its chat here, as it
                // was, and reads as closed: `banned` says why nothing can
                // be written.
                chat.banned = self.groups().is_group_banned(id).await?;
                // The private server the group lives on, by its relay; the
                // id of the chat stays `group:<id>`. A group of a private
                // server removed on purpose names none, and nothing can be
                // written in it (`servers::group_closed`).
                let closed = match servers::private_of_relay(&self.store, &g.relay_url).await {
                    Ok(server) => {
                        chat.server_id = server;
                        false
                    }
                    Err(e) if servers::is_unknown(&e) => true,
                    Err(e) => return Err(e),
                };
                chat.can_send = g.membership == "joined" && !chat.banned && !closed;
            }
        }
        Ok(chat)
    }

    /// Chats and groups in one list.
    pub async fn chats(&self, include_archived: bool) -> Result<Vec<ChatView>> {
        let mut out = Vec::new();
        for c in self.dm.list_chats(include_archived).await? {
            out.push(self.with_group(c).await?);
        }
        Ok(out)
    }

    pub async fn chat(&self, chat_id: &str) -> Result<Option<ChatView>> {
        match self.dm.chat(chat_id).await? {
            Some(c) => Ok(Some(self.with_group(c).await?)),
            None => Ok(None),
        }
    }

    // ─── Groups ─────────────────────────────────────────────────────────────

    pub async fn group_list(&self) -> Result<Vec<GroupView>> {
        let me = self.session_pubkey().await.ok_or(MessengerError::NotLoggedIn)?;
        self.groups().list(&me).await
    }

    /// What this device knows of the post-quantum protection of a group
    /// (`messenger_groups::GroupPqView`): whether the mark «группа
    /// защищена» stands, which members have no post-quantum key here, and
    /// whether this device waits for the secret of the account to open a
    /// key of the group. Told again as `group.pq` when it changes.
    pub async fn group_pq_state(&self, group_id: &str) -> Result<GroupPqView> {
        let me = self.session_pubkey().await.ok_or(MessengerError::NotLoggedIn)?;
        self.groups().pq_state(group_id, &me).await
    }

    pub async fn group_get(&self, group_id: &str) -> Result<GroupView> {
        let me = self.session_pubkey().await.ok_or(MessengerError::NotLoggedIn)?;
        self.groups().get(group_id, &me).await?.ok_or_else(|| MessengerError::Invalid("group_unknown".into()))
    }

    /// A new group: of the home set, or of the private server `server`
    /// (its id), where it lives and only there.
    pub async fn group_create(&self, kind: GroupKind, name: &str, about: &str, history_for_new: bool, server: Option<&str>) -> Result<GroupView> {
        let keys = self.session_keys().await?;
        let relay = self.group_relay(server.map(str::trim).filter(|s| !s.is_empty())).await?;
        let (view, outcome) = self.groups().create(&keys, kind, name, about, history_for_new, &relay).await?;
        self.group_driver.apply(outcome).await?;
        Ok(view)
    }

    pub async fn group_invite(&self, group_id: &str, who: &str) -> Result<InviteView> {
        let keys = self.session_keys().await?;
        let who = messenger_contacts::book::parse_key(who)?;
        let lock = self.groups().lock_of(group_id).await;
        let _guard = lock.lock().await;
        let (view, outcome) = self.groups().invite(&keys, group_id, &who).await?;
        self.group_driver.apply(outcome).await?;
        Ok(view)
    }

    /// `in`: invitations for me; `out`: those I sent.
    pub async fn group_invites(&self, direction: &str) -> Result<Vec<InviteView>> {
        self.groups().invites(direction).await
    }

    pub async fn group_answer_invite(&self, invite_id: &str, accept: bool) -> Result<()> {
        let keys = self.session_keys().await?;
        let outcome = self.groups().answer_invite(&keys, invite_id, accept).await?;
        self.group_driver.apply(outcome).await
    }

    /// Open a `veydan://group/…` link: join (public) or ask (private), on
    /// the server its `r=` names (of the home set or a private one of
    /// mine); a relay that is no server of mine is `server_unknown`, and
    /// nothing is written or sent for it.
    pub async fn group_open_link(&self, link: &str, note: &str) -> Result<GroupView> {
        let keys = self.session_keys().await?;
        let (view, outcome) = self.groups().open_link(&keys, link.trim(), note).await?;
        self.group_driver.apply(outcome).await?;
        self.group_get(&view.id).await
    }

    pub async fn group_answer_request(&self, group_id: &str, requester: &str, approve: bool) -> Result<GroupView> {
        let keys = self.session_keys().await?;
        let who = messenger_contacts::book::parse_key(requester)?;
        {
            let lock = self.groups().lock_of(group_id).await;
            let _guard = lock.lock().await;
            let outcome = if approve {
                self.groups().approve_request(&keys, group_id, &who).await?
            } else {
                self.groups().reject_request(&keys, group_id, &who).await?
            };
            self.group_driver.apply(outcome).await?;
        }
        self.group_get(group_id).await
    }

    /// Remove, ban, role, mute, settings, transfer, leave, disband.
    pub async fn group_act(&self, group_id: &str, body: OpBody) -> Result<GroupView> {
        let keys = self.session_keys().await?;
        {
            let lock = self.groups().lock_of(group_id).await;
            let _guard = lock.lock().await;
            let outcome = self.groups().act(&keys, group_id, body).await?;
            self.group_driver.apply(outcome).await?;
        }
        self.group_get(group_id).await
    }

    /// A new link for a public group: the old one stops opening what
    /// is said from now on.
    pub async fn group_rotate_link(&self, group_id: &str) -> Result<GroupView> {
        let epoch = repo::get(&self.store, group_id)
            .await?
            .map(|g| g.link_epoch as u32 + 1)
            .ok_or_else(|| MessengerError::Invalid("group_unknown".into()))?;
        self.group_act(group_id, OpBody::RotateLink { link_epoch: epoch }).await
    }

    /// Remove from this device a group I am no longer in.
    pub async fn group_forget(&self, group_id: &str) -> Result<()> {
        let lock = self.groups().lock_of(group_id).await;
        let _guard = lock.lock().await;
        let outcome = self.groups().forget(group_id).await?;
        self.group_driver.synced.lock().await.remove(group_id);
        self.group_driver.covered.lock().await.remove(group_id);
        forget_past(&self.store, group_id).await;
        let _ = self.ui.send(UiEvent { name: "chats.updated".into(), payload: serde_json::json!({}) });
        self.group_driver.apply(outcome).await
    }

    /// «Load earlier» in a group: the newest `limit` (at most
    /// `HISTORY_WINDOW_MAX`) events before `before` that this device
    /// lacks, from the relays. How many came; the caller then reads the
    /// messages before `before` again.
    pub async fn group_history(&self, group_id: &str, before: i64, limit: u32) -> Result<u32> {
        self.session_keys().await?;
        self.group_driver.history_before(group_id, before, limit.clamp(1, HISTORY_WINDOW_MAX)).await
    }

    /// `expiring`: a new message, tried for an hour; an edit is tried until
    /// it leaves.
    pub(crate) async fn publish_group_message(
        &self,
        message: MessageView,
        out: Outbound,
        tracking_id: &str,
        expiring: bool,
    ) -> Result<MessageView> {
        let local_id = if expiring { self.outbox.enqueue_message(out).await? } else { self.outbox.enqueue(out).await? };
        self.dm.attach_outbox(tracking_id, &local_id).await?;
        self.outbox.kick();
        Ok(self.dm.message(&message.id).await?.unwrap_or(message))
    }

    pub async fn group_send_text(&self, group_id: &str, text: &str, reply_to: Option<&str>) -> Result<MessageView> {
        self.group_send_text_as(group_id, text, TextFormat::Plain, reply_to).await
    }

    pub async fn group_send_text_as(&self, group_id: &str, text: &str, format: TextFormat, reply_to: Option<&str>) -> Result<MessageView> {
        self.group_send_text_with(group_id, text, format, reply_to, None).await
    }

    /// A text with the buttons of a bot under it (`dm_send_text_with`).
    pub async fn group_send_text_with(
        &self,
        group_id: &str,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
        kb: Option<&messenger_core::Keyboard>,
    ) -> Result<MessageView> {
        let keys = self.session_keys().await?;
        let (message, out) = {
            let lock = self.groups().lock_of(group_id).await;
            let _guard = lock.lock().await;
            self.group_driver.renew_stale_key(&keys, group_id).await?;
            self.groups().prepare_text_with(&keys, group_id, text, format, reply_to, kb).await?
        };
        let id = message.id.clone();
        self.publish_group_message(message, out, &id, true).await
    }

    pub async fn group_edit(&self, message_id: &str, text: &str) -> Result<MessageView> {
        self.group_edit_as(message_id, text, TextFormat::Plain).await
    }

    pub async fn group_edit_as(&self, message_id: &str, text: &str, format: TextFormat) -> Result<MessageView> {
        self.group_edit_with(message_id, text, format, None).await
    }

    /// The text of my message and its buttons (`dm_edit_with`).
    pub async fn group_edit_with(&self, message_id: &str, text: &str, format: TextFormat, kb: Option<&messenger_core::Keyboard>) -> Result<MessageView> {
        let keys = self.session_keys().await?;
        let group_id = self.group_of_message(message_id).await?.ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        let (message, tracking, out) = {
            let lock = self.groups().lock_of(&group_id).await;
            let _guard = lock.lock().await;
            self.group_driver.renew_stale_key(&keys, &group_id).await?;
            self.groups().prepare_edit_with(&keys, message_id, text, format, kb).await?
        };
        self.publish_group_message(message, out, &tracking, false).await
    }

    /// Remove a message for everyone in the group: my own, or as a
    /// moderator.
    pub async fn group_delete(&self, message_id: &str) -> Result<()> {
        let keys = self.session_keys().await?;
        let group_id = self.group_of_message(message_id).await?.ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        let (chat_id, tracking, out) = {
            let lock = self.groups().lock_of(&group_id).await;
            let _guard = lock.lock().await;
            self.group_driver.renew_stale_key(&keys, &group_id).await?;
            self.groups().prepare_delete(&keys, message_id).await?
        };
        let local_id = self.outbox.enqueue(out).await?;
        self.dm.attach_outbox(&tracking, &local_id).await?;
        self.outbox.kick();
        let _ = self.ui.send(UiEvent {
            name: messenger_dm::UI_EVENT_DM_UPDATED.into(),
            payload: serde_json::json!({ "chat_id": chat_id, "message_id": message_id }),
        });
        Ok(())
    }
}

impl MessengerRuntime {
    pub(crate) async fn is_group_message(&self, message_id: &str) -> Result<bool> {
        Ok(self.group_of_message(message_id).await?.is_some())
    }

    /// The group whose chat holds this message.
    pub(crate) async fn group_of_message(&self, message_id: &str) -> Result<Option<String>> {
        Ok(self.dm.message(message_id).await?.and_then(|m| m.chat_id.strip_prefix("group:").map(String::from)))
    }
}

impl MessengerRuntime {
    /// The link of a group as a QR code (SVG), for those who may share it.
    pub async fn group_link_qr(&self, group_id: &str) -> Result<String> {
        let link = self.group_get(group_id).await?.link.ok_or_else(|| MessengerError::Invalid("group_not_permitted".into()))?;
        messenger_groups::qr::link_svg(&link)
    }
}

impl MessengerRuntime {
    /// Remove a chat from this device. A group has to be left first.
    /// Its transfers end first, while their messages are still here.
    pub async fn chat_delete(&self, chat_id: &str) -> Result<()> {
        if let Some(group) = chat_id.strip_prefix("group:") {
            let me = self.session_pubkey().await;
            let joined = match &me {
                Some(me) => self.groups().get(group, me).await?.is_some_and(|g| g.membership == messenger_groups::service::MEMBERSHIP_JOINED),
                None => false,
            };
            if joined {
                return Err(MessengerError::Invalid("group_leave_first".into()));
            }
        }
        self.cancel_transfers_of_chat(chat_id).await;
        match chat_id.strip_prefix("group:") {
            Some(group) => self.group_forget(group).await,
            None => self.dm.delete_chat_by_me(chat_id).await,
        }
    }
}

/// The post-quantum care of a private group through the runtime.
#[cfg(test)]
mod pq_tests;

/// The history of the groups after a reconnect, through the runtime.
#[cfg(test)]
mod reconnect_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_testkit::FakeTransport;

    /// Row 151, second review: the secret as the groups read it through the
    /// bridge of the runtime. A failure of the store (the database for a
    /// moment) is the error, tried again with a backoff; a stored secret
    /// that is corrupt or that the box no longer decrypts is «no secret» —
    /// nothing but a new secret heals it, and its writing moves
    /// `secret_changes` — or every group would be looked at again for ever.
    #[tokio::test]
    async fn a_secret_that_does_not_read_for_a_moment_is_an_error_and_a_corrupt_one_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(messenger_testkit::MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(
            messenger_core::MessengerConfig::new(dir.path().join("messenger")),
            store.clone(),
        )
        .await
        .unwrap();
        rt.relays().set_silent(true).await.unwrap();
        crate::testing::log_in(&rt).await;
        let bridge = GroupPqBridge::new(rt.pq.clone(), rt.identity.clone());
        assert!(bridge.secret().await.unwrap().is_none(), "nothing stored");
        let pq = messenger_identity::PqIdentity {
            secret: veydan_pq::AccountSecret::from_bytes([7; 32]),
            generation: 1,
        };
        rt.secrets()
            .put(messenger_identity::PQ_SECRET_REF, &pq.to_stored()[..])
            .await
            .unwrap();
        let held = bridge.secret().await.unwrap().expect("the secret");
        assert_eq!(held.public_key(), pq.secret.kem().public_key());

        // The database does not answer once: the error, then the secret.
        store.fail_next_get(messenger_identity::PQ_SECRET_REF);
        assert!(matches!(
            bridge.secret().await,
            Err(MessengerError::Storage(_))
        ));
        assert!(bridge.secret().await.unwrap().is_some());
        store.fail_every_get(true);
        assert!(bridge.earlier().await.is_err(), "the earlier ones as well");
        store.fail_every_get(false);

        // The box no longer decrypts it, or its stored form is broken: the
        // identity says so, the groups read no secret.
        store.spoil(messenger_identity::PQ_SECRET_REF);
        assert!(matches!(
            rt.identity().pq().await,
            Err(MessengerError::Crypto(_))
        ));
        assert!(bridge.secret().await.unwrap().is_none());
        store.heal(messenger_identity::PQ_SECRET_REF);
        rt.secrets()
            .put(messenger_identity::PQ_SECRET_REF, &[0x01, 2, 3])
            .await
            .unwrap();
        assert!(matches!(
            rt.identity().pq().await,
            Err(MessengerError::Crypto(_))
        ));
        assert!(bridge.secret().await.unwrap().is_none());
    }

    /// `n` events of `group`, one per second from `from`, straight into the
    /// store: the row-by-row insert is too slow for tens of thousands.
    async fn fill(store: &Store, group: &str, from: i64, n: i64) {
        fill_kind(store, group, KIND_GROUP_EVENT, from, n).await;
    }

    async fn fill_kind(store: &Store, group: &str, kind: u16, from: i64, n: i64) {
        for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
            let values = chunk.iter().map(|_| "(?, ?, ?, ?, 0, '{}', ?)").collect::<Vec<_>>().join(", ");
            let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO msg_events_raw (event_id, kind, pubkey, created_at, received_at, source_json, raw_json) VALUES {values}"
            )));
            for i in chunk {
                let id = format!("{}{:04x}{:012x}{:016x}", &group[..32], kind, from, *i);
                q = q.bind(id).bind(i64::from(kind)).bind("ab".repeat(32)).bind(from + i).bind(format!("{{\"tags\":[[\"h\",\"{group}\"]]}}"));
            }
            q.execute(store.pool()).await.unwrap();
        }
    }

    /// The relay holds the words of the journal under their own kind beside
    /// the events of the group, and the reconciliation asks for both: the
    /// local ids of both go along, or the relay would send the journal
    /// again every time.
    #[tokio::test]
    async fn the_reconciliation_carries_the_journal_too() {
        let store = Store::open_in_memory().await.unwrap();
        let g = "f".repeat(64);
        fill(&store, &g, 1_000, 10).await;
        fill_kind(&store, &g, KIND_GROUP_JOURNAL, 2_000, 3).await;
        let t = FakeTransport::new();
        request_since(&store, &t, Scope::Own, std::slice::from_ref(&g), None).await.unwrap();
        let sent = t.sent();
        let (filter, local) = sync_of(&sent[0]);
        assert_eq!(filter["kinds"], serde_json::json!([9, 20009, 1009]));
        assert_eq!(local.len(), 13, "the events and the journal");
        let t = FakeTransport::new();
        request_since(&store, &t, Scope::Server { id: "s".into() }, std::slice::from_ref(&g), None).await.unwrap();
        assert_eq!(sync_of(&t.sent()[0]).1.len(), 13, "of a server's group too");
    }

    /// A page of key envelopes is asked for by the id of its event alone,
    /// under its own kind, with nothing local beside it: it is no part of
    /// what a group's subscription or its reconciliation carries.
    #[tokio::test]
    async fn a_page_of_key_envelopes_is_asked_for_by_its_id() {
        let ids = vec!["1".repeat(64), "2".repeat(64)];
        let live = Relays { inner: FakeTransport::new(), answered: true };
        assert!(request_pages(&live, Scope::Server { id: "s".into() }, &ids).await.unwrap());
        let sent = live.inner.sent();
        assert_eq!(sent.len(), 1);
        let (filter, local) = sync_of(&sent[0]);
        assert_eq!(filter, &serde_json::json!({ "kinds": [1010], "ids": ids }));
        assert!(local.is_empty());
        assert!(matches!(&sent[0], Outbound::Sync { scope: Scope::Server { id }, .. } if id == "s"));
        let dead = Relays { inner: FakeTransport::new(), answered: false };
        assert!(!request_pages(&dead, Scope::Own, &ids).await.unwrap(), "no relay answered");
        // The subscription of a group and its reconciliation do not name the kind.
        let filter = filters::group_events(&["a".repeat(64)], None);
        assert!(!filter.0["kinds"].as_array().unwrap().contains(&serde_json::json!(1010)));
    }

    fn sync_of(out: &Outbound) -> (&serde_json::Value, &Vec<SyncItem>) {
        match out {
            Outbound::Sync { filter, local, .. } => (&filter.0, local),
            other => panic!("not a sync: {other:?}"),
        }
    }

    /// The reconciliation by cursor carries every local id since the
    /// cursor, thirty thousand of them, so the relays send back only what
    /// is missing.
    #[tokio::test]
    async fn the_reconciliation_by_cursor_sends_every_local_id() {
        let store = Store::open_in_memory().await.unwrap();
        let g = "c".repeat(64);
        fill(&store, &g, 1_000, 30_000).await;
        let t = FakeTransport::new();
        request_since(&store, &t, Scope::Own, std::slice::from_ref(&g), Some(500)).await.unwrap();
        let sent = t.sent();
        let (filter, local) = sync_of(&sent[0]);
        assert_eq!(local.len(), 30_000, "nothing is cut off");
        assert_eq!(filter["since"], 500);
        assert!(filter.get("until").is_none());
        let t = FakeTransport::new();
        request_since(&store, &t, Scope::Own, &[g], Some(21_000)).await.unwrap();
        assert_eq!(sync_of(&t.sent()[0]).1.len(), 10_000, "by the cursor: what is newer than it");
        let t = FakeTransport::new();
        request_since(&store, &t, Scope::Server { id: "s".into() }, &["c".repeat(64)], Some(21_000)).await.unwrap();
        assert_eq!(sync_of(&t.sent()[0]).1.len(), 10_000, "of a server's group too");
    }

    /// One window of the past: bounded above, limited, of this group alone,
    /// with the local ids of the same window beside it.
    #[tokio::test]
    async fn a_window_of_the_past_is_one_group_up_to_the_bound() {
        let store = Store::open_in_memory().await.unwrap();
        let mine = "d".repeat(64);
        let other = "e".repeat(64);
        fill(&store, &mine, 1_000, 100).await;
        fill(&store, &other, 1_000, 100).await;
        let t = FakeTransport::new();
        let (known, _) = request_window(&store, &t, Scope::Own, &mine, 1_049, 200).await.unwrap();
        assert_eq!(known, 50);
        let sent = t.sent();
        let (filter, local) = sync_of(&sent[0]);
        assert_eq!(filter, &serde_json::json!({ "kinds": [9], "#h": [mine], "until": 1_049, "limit": 200 }));
        assert_eq!(local.len(), 50);
        assert!(local.iter().all(|i| i.created_at.secs() <= 1_049));
        assert_eq!(settle_window(&store, &mine, 1_049, known).await, 0, "nothing came");
    }

    /// The pool as the relays answer a window: `answered` names one that
    /// carried it through, or none (a link dead under «connected»).
    struct Relays {
        inner: FakeTransport,
        answered: bool,
    }

    #[async_trait::async_trait]
    impl Transport for Relays {
        async fn send(&self, out: Outbound) -> Result<messenger_core::Ack> {
            let mut ack = self.inner.send(out).await?;
            if self.answered {
                ack.accepted_by.push(RelayUrl::parse("wss://relay.example").unwrap());
            }
            Ok(ack)
        }

        fn events(&self) -> mpsc::Receiver<messenger_core::RawEvent> {
            self.inner.events()
        }

        async fn status(&self) -> messenger_core::traits::RelayStatusSnapshot {
            self.inner.status().await
        }
    }

    /// Empty windows no relay answered are no misses, however many: the
    /// past is asked again once the link is back. Two the relays answered
    /// empty are its end, as ever.
    #[tokio::test]
    async fn an_empty_window_counts_only_when_the_relays_answered_it() {
        let store = Store::open_in_memory().await.unwrap();
        let g = "a".repeat(64);
        fill(&store, &g, 1_000, 100).await;
        let dead = Relays { inner: FakeTransport::new(), answered: false };
        for _ in 0..WINDOW_MISSES_ENOUGH + 1 {
            let err = window_of_past(&store, &dead, Scope::Own, &g, 1_049, 200).await.unwrap_err();
            assert!(matches!(err, MessengerError::Transport(_)), "{err:?}");
        }
        assert_eq!(dead.inner.sent().len(), WINDOW_MISSES_ENOUGH as usize + 1, "asked each time, the relays' requests as before");
        assert_eq!(oldest_fetched(&store, &g).await, None, "no miss noted");
        let live = Relays { inner: FakeTransport::new(), answered: true };
        assert_eq!(window_of_past(&store, &live, Scope::Own, &g, 1_049, 200).await.unwrap(), 0);
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_049, 1)));
        assert_eq!(window_of_past(&store, &live, Scope::Own, &g, 1_049, 200).await.unwrap(), 0);
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_049, WINDOW_MISSES_ENOUGH)), "the end");
    }

    /// Two empty windows in a row mark the past as fetched; a full one
    /// starts the count again and keeps the lowest bound.
    #[tokio::test]
    async fn the_misses_of_a_group_are_counted_at_its_lowest_bound() {
        let store = Store::open_in_memory().await.unwrap();
        let g = "f".repeat(64);
        assert_eq!(oldest_fetched(&store, &g).await, None);
        note_window(&store, &g, 1_049, 0).await;
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_049, 1)));
        note_window(&store, &g, 1_020, 0).await;
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_020, 2)));
        note_window(&store, &g, 1_030, 7).await;
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_020, 0)));
        settings::set(&store, &format!("group.{g}.oldest_fetched"), "1049 2").await.unwrap();
        forget_past(&store, &g).await;
        assert_eq!(oldest_fetched(&store, &g).await, None, "forgotten with the group");
        assert_eq!(settings::get(&store, &format!("group.{g}.oldest_fetched")).await.unwrap(), None, "the old key too");
    }

    /// The end an older version noted, drops of the link counted, is not
    /// believed: the past is asked of the relays again.
    #[tokio::test]
    async fn the_end_noted_before_the_answers_counted_is_asked_again() {
        let store = Store::open_in_memory().await.unwrap();
        let g = "b".repeat(64);
        fill(&store, &g, 1_000, 100).await;
        settings::set(&store, &format!("group.{g}.oldest_fetched"), "1049 2").await.unwrap();
        assert_eq!(oldest_fetched(&store, &g).await, None);
        let live = Relays { inner: FakeTransport::new(), answered: true };
        assert_eq!(window_of_past(&store, &live, Scope::Own, &g, 1_049, 200).await.unwrap(), 0);
        assert_eq!(live.inner.sent().len(), 1, "asked");
        assert_eq!(oldest_fetched(&store, &g).await, Some((1_049, 1)));
    }
}
