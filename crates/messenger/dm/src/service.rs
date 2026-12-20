// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Chats and messages. Everything here is local state plus event
//! building; sending is the runtime's job (it enqueues the returned
//! `Outbound`s and reports the outbox id back with `attach_outbox`).

use crate::view::{preview, preview_of, ChatView, MessageView, ReactionView, ReplyPreview};
use crate::pq::{Ask, PqDirectory};
use crate::wrap::{SealTo, Wake, Wrapped};
use crate::view::CardView;
use crate::botcard::BotCard;
use crate::keyboard::KbState;
use crate::peer::DmPeer;
use crate::relations::InboundGate;
use messenger_contacts::{ContactCard, ContactService, ProfileService};
use messenger_core::envelope::{KIND_OWN_RUMOR, KIND_PEER_NOTE_RUMOR, T_CONTACT, T_CONTROL, T_DELETE, T_EDIT, T_MEDIA, T_TEXT};
use messenger_core::traits::{Notice, UiEvent};
use messenger_core::{
    Clock, Context, DmInbound, Effect, Envelope, EventSource, Keyboard, MessengerError, Outbound, PubKey, RelayUrl, Result, TextFormat,
};
use messenger_store::chats::{self, ChatRow};
use messenger_store::messages::{self as repo, MessageRow, NewMessage};
use messenger_store::shared::{self, Counts, Section};
use messenger_store::{dm_held, dm_routes, pq_keys, reactions, receipts, search, servers, settings, Store};
use nostr::key::Keys;
use nostr::nips::nip19::ToBech32;
use nostr::prelude::PublicKey;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

pub const UI_EVENT_DM_MESSAGE: &str = "dm.message";
pub const UI_EVENT_DM_UPDATED: &str = "dm.updated";
pub const UI_EVENT_CHATS_UPDATED: &str = "chats.updated";
/// `{peer, classical}`: the newest message of `peer` (64 hex) whose wrap
/// is known came under NIP-44 (`classical: true`), or under the hybrid
/// seal again (`false`) — told when that changes, so the page reads the
/// mark of the chat again (`MessengerRuntime::pq_chat_mark`). Each
/// message says how it came by itself (`MessageView.seal`).
pub const UI_EVENT_PQ_PEER_SEAL: &str = "pq.peer_seal";

/// Plaintext budget of one message. NIP-44 caps the padded plaintext at
/// 64 KiB and the rumor JSON wraps the text, so stay well below.
pub const MAX_TEXT_BYTES: usize = 32 * 1024;
/// A message that is stored locally and ready to be published.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// The visible message this action concerns (for edits and deletes:
    /// the target after the change).
    pub message: MessageView,
    /// Row that tracks the publish status (the message itself, or the
    /// hidden edit/delete row).
    pub tracking_id: String,
    pub to_peer: Outbound,
    pub to_self: Option<Outbound>,
    /// Control signals that accompany the message (a request's
    /// `dm_accept`), to be published after it.
    pub followups: Vec<Outbound>,
    /// The followups go out before the message: an accept with the
    /// invitation that opens the door must reach the peer first.
    pub followups_first: bool,
    /// The message was a request: the peer is now my contact and the host
    /// should put them in the address book.
    pub became_contact: bool,
    pub events: Vec<UiEvent>,
    /// A new message the user can see: its copies are tried for an hour
    /// and then given up. An edit or a deletion is tried until it leaves.
    pub expiring: bool,
}

/// What `land` shows: a message being stored, or a held one let through.
struct Landing<'a> {
    chat_id: &'a str,
    peer: &'a DmPeer,
    id: &'a str,
    envelope: &'a Envelope,
    content_type: &'a str,
    text: Option<&'a str>,
    card_line: Option<String>,
    sender: &'a PubKey,
    at: i64,
    from_me: bool,
    historical: bool,
    /// The wrap of the message waited for the post-quantum secret of the
    /// account and opened only now (`messenger_core::inbound::as_waited`):
    /// history to everything else, and not read yet whatever its date.
    waited: bool,
}

/// Up to when the peers of one chat have read it: the peer of a direct
/// chat (`peer`), the members of a group (`peer` is `None`).
struct Marks {
    peer: Option<String>,
    reads: Vec<(String, i64)>,
    show_read: bool,
    /// Whose reactions are shown as mine.
    me: Option<String>,
}

#[derive(Clone)]
pub struct DmService {
    pub(crate) store: Store,
    pub(crate) contacts: ContactService,
    pub(crate) profiles: ProfileService,
    pub(crate) clock: Arc<dyn Clock>,
    /// Incoming messages at or after this time count as unread even when
    /// they predate the session (they arrived while we were offline).
    /// Negative: not set, the session start is used.
    pub(crate) unread_floor: Arc<AtomicI64>,
    /// Relationship gate. On by default; off means every chat behaves as
    /// `full_chat` (tests of the plain message flow, emergency switch).
    pub(crate) gate: Arc<AtomicBool>,
    /// Keys of the running session, for answers the handler must sign
    /// itself (confirm-back). `None` while locked: no answers are sent.
    pub(crate) signer: Arc<RwLock<Option<Keys>>>,
    /// The pinned key of the bot of Veydan Cloud (`with_bot`). `None`: no
    /// key is a bot.
    pub(crate) bot: Option<PubKey>,
    /// What is known of my list of relations, and what the relays are owed
    /// of it (`crate::snapshot`).
    pub(crate) relations: Arc<crate::snapshot::Shared>,
    /// The presses heard lately, by (message, data, presser), with when:
    /// told once within `PRESS_DEDUP_SECS` (`crate::keyboard`).
    pub(crate) presses: Arc<std::sync::Mutex<crate::keyboard::PressesSeen>>,
    /// Whose post-quantum keys this device knows (`crate::pq`): the table
    /// of the keys kept until the runtime installs its own (`set_pq`).
    /// One for every clone of the service.
    pub(crate) pq: Arc<RwLock<Arc<dyn PqDirectory>>>,
    /// The turn of the writers of the relations (`Self::in_turn`): one at
    /// a time, from the read of a relation to its write. One for every
    /// clone of the service.
    pub(crate) relations_turn: Arc<tokio::sync::Mutex<()>>,
}

impl DmService {
    pub fn new(store: Store, contacts: ContactService, profiles: ProfileService, clock: Arc<dyn Clock>) -> Self {
        let kept: Arc<dyn PqDirectory> = Arc::new(crate::pq::Kept(store.clone()));
        Self {
            pq: Arc::new(RwLock::new(kept)),
            store,
            contacts,
            profiles,
            clock,
            unread_floor: Arc::new(AtomicI64::new(-1)),
            gate: Arc::new(AtomicBool::new(true)),
            signer: Arc::new(RwLock::new(None)),
            bot: None,
            relations: Arc::default(),
            presses: Arc::default(),
            relations_turn: Arc::default(),
        }
    }

    /// The pinned key of the bot of Veydan Cloud, 64 hex (messenger-wire.md
    /// §3, "Карточки бота"). Its messages need no approval: the chat with
    /// it is a full one from its first message, with no request to answer,
    /// until I block it; an envelope of it that is no message of a chat is
    /// a card (`botcard`). Nothing else is given to it: its signals are
    /// not heard, and for notes, presence and calls it is whoever the
    /// relationship says, a stranger.
    pub fn with_bot(mut self, pubkey_hex: Option<&str>) -> Self {
        self.bot = pubkey_hex.and_then(PubKey::parse);
        self
    }

    /// Whether `peer` is the pinned bot.
    pub fn is_bot(&self, peer: &PubKey) -> bool {
        self.bot.as_ref() == Some(peer)
    }

    /// Whether what came at `at` is news to this device: it came with the
    /// running session, or while the device was off (`unread_floor`). What
    /// a fresh device restores from history is not.
    fn is_news(&self, at: i64, historical: bool) -> bool {
        let floor = self.unread_floor.load(Ordering::SeqCst);
        !historical || (floor >= 0 && at >= floor)
    }

    pub fn set_gate(&self, on: bool) {
        self.gate.store(on, Ordering::SeqCst);
    }

    pub fn gate_enabled(&self) -> bool {
        self.gate.load(Ordering::SeqCst)
    }

    pub fn set_signer(&self, keys: Option<Keys>) {
        *self.signer.write().unwrap() = keys;
    }

    /// The directory of post-quantum keys every wrap of this service, and
    /// of its clones, is sealed by from now on (`crate::pq`).
    pub fn set_pq(&self, directory: Arc<dyn PqDirectory>) {
        *self.pq.write().unwrap() = directory;
    }

    // ─── Wraps ──────────────────────────────────────────────────────────────
    //
    // Every wrap the app sends is built here: the keys its copies are
    // sealed to come from the directory, and the builders of
    // `crate::wrap` do the rest. A copy whose receiver has a key is
    // hybrid; no argument makes it a NIP-44 one.

    pub(crate) fn pq_directory(&self) -> Arc<dyn PqDirectory> {
        self.pq.read().unwrap().clone()
    }

    /// The post-quantum key of my account as this device knows it: what my
    /// own copies and the notes to my devices are sealed to. `None`: none
    /// known, they are NIP-44 wraps.
    ///
    /// «None known» is not «my account has none» until a relay told this
    /// device of my record in this session (decision D23 of
    /// internal/pq-plan.md): a note to my own devices waits for that, once
    /// and bounded ([`Ask::Wait`]), so it is built where a wait is
    /// allowed. Two places are not:
    ///
    /// - the turn of the writers of a relation: nothing waits for a relay
    ///   there, and a note built in it takes what is held ([`Ask::Held`]).
    ///   A note to my devices decides nothing from a relation outside that
    ///   turn, so nothing it read goes stale by the wait;
    /// - the gate of the ingress, while an event is handled
    ///   (`messenger_core::inbound::gated`): every other event would wait
    ///   with it. The directory of the runtime neither waits there nor
    ///   answers «none» for a key it does not know yet: it refuses
    ///   (`pq_own_unknown`), and no NIP-44 note leaves a device that only
    ///   has not heard of its account's key. A handler that owes my
    ///   devices a note hands it out and seals it outside the gate, as the
    ///   calls do with their journal (`messenger_calls`, `OwnNotes`).
    ///
    /// What the wait costs an account without the protection, accepted:
    /// one question per session, tens of milliseconds with a relay that
    /// answers, none at all once the device knows the account has no
    /// record (the fact kept from a session before, internal/messenger-wire.md
    /// §8, M14); with relays connected and silent, up to five seconds on
    /// the first note, then once in a minute at most, until the bound of
    /// the questions, past which nothing waits.
    pub async fn seal_to_me(&self, keys: &Keys) -> Result<Option<messenger_giftwrap::KemPublicKey>> {
        let me = PubKey::parse(&keys.public_key().to_hex()).ok_or_else(|| MessengerError::Crypto("own key".into()))?;
        let ask = if Self::within_turn() { Ask::Held } else { Ask::Wait };
        self.pq_directory().key_of(&me, &me, None, ask).await
    }

    /// The keys the two copies of a wrap to `peer` are sealed to: the
    /// peer's and mine, both asked as `ask` says. With [`Ask::Wait`] (a
    /// message a person sends, [`Self::seal_for_message`]) the key of my
    /// own account waits as the peer's does: for the one answer of a
    /// relay about my record that this device lacks at the start of a
    /// session (decision D23), never inside the turn of the writers of a
    /// relation. With [`Ask::Held`] (what the app sends by itself, built
    /// after its sender decided from the relation) nothing waits, and a
    /// copy to myself made before that answer is sealed to what is held.
    pub async fn seal_to(&self, keys: &Keys, peer: &DmPeer, ask: Ask) -> Result<SealTo> {
        let me = PubKey::parse(&keys.public_key().to_hex()).ok_or_else(|| MessengerError::Crypto("own key".into()))?;
        let directory = self.pq_directory();
        let own_ask = if Self::within_turn() { Ask::Held } else { ask };
        let mine = directory.key_of(&me, &me, None, own_ask).await?;
        if peer.key == me {
            return Ok(SealTo { peer: mine.clone(), me: mine });
        }
        let theirs = directory.key_of(&me, &peer.key, peer.server(), ask).await?;
        Ok(SealTo { peer: theirs, me: mine })
    }

    /// The wraps of `events` are sealed to `key`, the key of my account:
    /// when this device will not open them itself they are named as its
    /// own among the wraps that wait (`PqDirectory::waits_for_own`).
    pub(crate) async fn own_sealed(&self, key: Option<&messenger_giftwrap::KemPublicKey>, events: &[&messenger_core::outbound::WireEvent]) -> Result<()> {
        let Some(key) = key else { return Ok(()) };
        if events.is_empty() || !self.pq_directory().waits_for_own(key) {
            return Ok(());
        }
        let now = self.clock.now().secs();
        for event in events {
            let created_at = event.json["created_at"].as_i64().unwrap_or(now);
            let expires_at = event.json["tags"]
                .as_array()
                .and_then(|tags| tags.iter().find(|t| t[0] == "expiration"))
                .and_then(|t| t[1].as_str()?.parse().ok());
            messenger_store::pq_pending::put_mine(&self.store, &event.id, created_at, expires_at, now).await?;
        }
        Ok(())
    }

    /// The copies of `w` that are to my own account, named when they must
    /// be (`own_sealed`).
    async fn wrapped(&self, keys: &Keys, peer: &DmPeer, to: &SealTo, w: Wrapped) -> Result<Wrapped> {
        let mut own: Vec<&messenger_core::outbound::WireEvent> = w.to_self.iter().collect();
        if peer.key.as_hex() == keys.public_key().to_hex() {
            own.push(&w.to_peer);
        }
        self.own_sealed(to.me.as_ref(), &own).await?;
        Ok(w)
    }

    /// `crate::wrap::wrap_as`, each copy sealed to the key this device
    /// knows of its receiver ([`Ask::Held`]).
    ///
    /// The seal and the naming of my own copies are boxed, here and in
    /// every builder below: they wait on the directory and write to the
    /// store, a future of kilobytes, and what sends a wrap by the way (the
    /// signals of a call, a receipt, a note of presence, of a group or to
    /// my devices, a confirm) would carry it all inline, up to the
    /// commands of the app on the bridge thread of Android
    /// (`command_futures` of the app).
    pub async fn wrap_as(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        content: &str,
        created_at: i64,
        reply_to: Option<&str>,
        wake: Wake,
    ) -> Result<Wrapped> {
        let peer = peer.into();
        Box::pin(async move {
            let to = self.seal_to(keys, &peer, Ask::Held).await?;
            let w = crate::wrap::wrap_as_to(keys, &peer, content, created_at, reply_to, wake, &to)?;
            self.wrapped(keys, &peer, &to, w).await
        })
        .await
    }

    /// `crate::wrap::wrap_expiring`, sealed as [`Self::wrap_as`].
    pub async fn wrap_expiring(&self, keys: &Keys, peer: impl Into<DmPeer>, content: &str, created_at: i64, expiration: i64) -> Result<Wrapped> {
        let peer = peer.into();
        Box::pin(async move {
            let to = self.seal_to(keys, &peer, Ask::Held).await?;
            let w = crate::wrap::wrap_expiring_to(keys, &peer, content, created_at, expiration, &to)?;
            self.wrapped(keys, &peer, &to, w).await
        })
        .await
    }

    /// `crate::wrap::wrap_note`, sealed as [`Self::wrap_as`].
    pub async fn wrap_note(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        content: &str,
        created_at: i64,
        self_copy: bool,
        expiration: Option<i64>,
    ) -> Result<Wrapped> {
        self.wrap_note_as(keys, peer, content, created_at, expiration, Wake::Nobody, self_copy.then_some(Wake::Nobody)).await
    }

    /// `crate::wrap::wrap_note_as`, sealed as [`Self::wrap_as`].
    #[allow(clippy::too_many_arguments)]
    pub async fn wrap_note_as(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        content: &str,
        created_at: i64,
        expiration: Option<i64>,
        peer_wake: Wake,
        self_copy: Option<Wake>,
    ) -> Result<Wrapped> {
        let peer = peer.into();
        Box::pin(async move {
            let to = self.seal_to(keys, &peer, Ask::Held).await?;
            let w = crate::wrap::wrap_note_as_to(keys, &peer, content, created_at, expiration, peer_wake, self_copy, &to)?;
            self.wrapped(keys, &peer, &to, w).await
        })
        .await
    }

    /// `crate::wrap::wrap_own`, sealed to the key of my account when this
    /// device knows one.
    pub async fn wrap_own(&self, keys: &Keys, content: &str, created_at: i64) -> Result<messenger_core::outbound::WireEvent> {
        self.wrap_own_on(keys, content, created_at, None).await
    }

    /// `crate::wrap::wrap_own_on`, sealed as [`Self::wrap_own`].
    pub async fn wrap_own_on(&self, keys: &Keys, content: &str, created_at: i64, server: Option<&str>) -> Result<messenger_core::outbound::WireEvent> {
        Box::pin(async move {
            let kem = self.seal_to_me(keys).await?;
            let event = crate::wrap::wrap_own_on_to(keys, content, created_at, server, kem.as_ref())?;
            self.own_sealed(kem.as_ref(), &[&event]).await?;
            Ok(event)
        })
        .await
    }

    /// `crate::keynotes::wrap_own_now`, sealed as [`Self::wrap_own`].
    pub async fn wrap_own_now(&self, keys: &Keys, content: &str, created_at: i64) -> Result<messenger_core::outbound::WireEvent> {
        Box::pin(async move {
            let kem = self.seal_to_me(keys).await?;
            let event = crate::keynotes::wrap_own_now(keys, kem.as_ref(), content, created_at)?;
            self.own_sealed(kem.as_ref(), &[&event]).await?;
            Ok(event)
        })
        .await
    }

    /// See `unread_floor`. The runtime sets it to the end of the previous
    /// session; a fresh database keeps the default, so restored history is
    /// not flagged as unread.
    pub fn set_unread_floor(&self, at: i64) {
        self.unread_floor.store(at, Ordering::SeqCst);
    }

    pub fn unread_floor(&self) -> i64 {
        self.unread_floor.load(Ordering::SeqCst)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    // ─── Chats ──────────────────────────────────────────────────────────────

    pub async fn list_chats(&self, include_archived: bool) -> Result<Vec<ChatView>> {
        let rows = chats::list(&self.store, include_archived).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(self.chat_view(r).await?);
        }
        Ok(out)
    }

    pub async fn chat(&self, chat_id: &str) -> Result<Option<ChatView>> {
        match chats::get(&self.store, chat_id).await? {
            Some(r) => Ok(Some(self.chat_view(r).await?)),
            None => Ok(None),
        }
    }

    /// Open (creating if needed) the DM chat with `peer`: the home chat for
    /// a `&PubKey`, the private one for a `DmPeer` on a server.
    pub async fn open_chat(&self, peer: impl Into<DmPeer>) -> Result<ChatView> {
        let peer = peer.into();
        let row = chats::ensure_dm(&self.store, peer.key.as_hex(), peer.server()).await?;
        self.chat_view(row).await
    }

    pub async fn set_pinned(&self, chat_id: &str, pinned: bool) -> Result<()> {
        self.set_chat_pref(chat_id, chats::Pref::Pinned, pinned).await
    }

    pub async fn set_archived(&self, chat_id: &str, archived: bool) -> Result<()> {
        self.set_chat_pref(chat_id, chats::Pref::Archived, archived).await
    }

    /// For direct chats and groups alike: nothing from a muted chat is
    /// told, no sound and no notification.
    pub async fn set_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        self.set_chat_pref(chat_id, chats::Pref::Muted, muted).await
    }

    /// A choice of a chat made here: my other devices take it from the
    /// snapshot (`snapshot::Header::chats`).
    async fn set_chat_pref(&self, chat_id: &str, pref: chats::Pref, on: bool) -> Result<()> {
        chats::set_pref(&self.store, chat_id, pref, on, self.clock.now().secs()).await?;
        self.mark_relations_owed().await
    }

    /// The chat goes, as what a decision does (a block, a request that ran
    /// out): the decision itself reaches my other devices.
    pub async fn delete_chat(&self, chat_id: &str) -> Result<()> {
        chats::delete(&self.store, chat_id, self.clock.now().secs()).await
    }

    /// Deleted by me: gone from every device of mine, as the tombstone
    /// travels in the snapshot (`snapshot::Header::deleted`).
    pub async fn delete_chat_by_me(&self, chat_id: &str) -> Result<()> {
        self.delete_chat(chat_id).await?;
        self.mark_relations_owed().await
    }

    pub async fn total_unread(&self) -> Result<i64> {
        chats::total_unread(&self.store).await
    }

    async fn chat_view(&self, r: ChatRow) -> Result<ChatView> {
        let chat = DmPeer::of_row(&r);
        let peer = chat.as_ref().map(|c| c.key.clone());
        let (mut title, mut picture, mut is_contact) = (String::new(), None, false);
        let mut says_bot = false;
        let mut npub = None;
        if let Some(pk) = &peer {
            npub = PublicKey::from_hex(pk.as_hex()).ok().and_then(|p| p.to_bech32().ok());
            if let Some(c) = self.contacts.get(pk).await? {
                title = c.label();
                picture = c.profile.as_ref().and_then(|p| p.picture.clone());
                says_bot = c.profile.as_ref().is_some_and(|p| p.bot);
                is_contact = true;
            } else if let Some(p) = self.profiles.get(pk).await? {
                title = p.label();
                picture = p.picture.clone();
                says_bot = p.bot;
            }
            if title.trim().is_empty() {
                let n = npub.clone().unwrap_or_else(|| pk.as_hex().to_string());
                title = format!("{}…{}", &n[..12.min(n.len())], &n[n.len().saturating_sub(4)..]);
            }
        }
        // The newest message, when it is the one the line speaks of (`chats::touch` and
        // `recompute_last` keep the line; a message held back since may differ).
        let last_body = match repo::last_shown(&self.store, &r.id).await? {
            Some(row) if Some(row.created_at) == r.last_message_at => crate::body::body_of_row(&row),
            _ => None,
        };
        let (mode, can_send) = match &chat {
            Some(c) => self.mode_of(&r.id, c).await?,
            None => (crate::relationship::ScreenMode::FullChat, true),
        };
        let pinned_bot = chat.as_ref().is_some_and(|c| self.is_bot_chat(c));
        Ok(ChatView {
            id: r.id,
            kind: r.kind,
            server_id: r.server_id,
            peer_pubkey: r.peer_pubkey,
            peer_npub: npub,
            title,
            picture,
            is_contact,
            is_muted: r.muted,
            unread: r.unread,
            last_message_at: r.last_message_at,
            last_body,
            // The line the store keeps is the text as it came: a key of a
            // server in it is not shown in the list (`body::redact_secrets`).
            last_preview: r.last_preview.map(|p| crate::body::redact_secrets(&p)),
            pinned: r.pinned,
            archived: r.archived,
            mode: mode.as_str().into(),
            can_send,
            bot: pinned_bot,
            is_bot: pinned_bot || says_bot,
            banned: match &peer {
                Some(pk) => self.is_banned(pk).await?,
                None => false,
            },
        })
    }

    // ─── Messages ───────────────────────────────────────────────────────────

    /// The messages of a chat as a member sees them: what waits for a
    /// moderator in a group is left out unless it is mine.
    pub async fn messages(&self, chat_id: &str, before: Option<i64>, limit: i64) -> Result<Vec<MessageView>> {
        self.messages_as(chat_id, before, limit, false).await
    }

    /// The messages of a chat; a `moderator` of the group is given the
    /// rows that wait for one too (`review = pending`). Who is a
    /// moderator is the group's to say (`messenger_groups`), so the
    /// caller says it.
    pub async fn messages_as(&self, chat_id: &str, before: Option<i64>, limit: i64, moderator: bool) -> Result<Vec<MessageView>> {
        let rows = repo::list(&self.store, chat_id, before, limit.clamp(1, 500), moderator).await?;
        self.views(chat_id, rows).await
    }

    /// The messages of a chat that the search finds (`search::in_chat`):
    /// the newest first, as the chat shows them; how many there are; and
    /// where the next page starts, absent on the last.
    pub async fn search_in(
        &self,
        chat_id: &str,
        query: &str,
        before: Option<&search::Cursor>,
        limit: i64,
        moderator: bool,
    ) -> Result<(Vec<MessageView>, i64, Option<search::Cursor>)> {
        let limit = limit.clamp(1, 500);
        // One row past the page says whether there is another: a last page
        // that is full gives no cursor to a page of nothing.
        let (mut rows, total) = search::in_chat(&self.store, chat_id, query, before, limit + 1, moderator).await?;
        let more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|r| search::Cursor { created_at: r.created_at, id: r.id.clone() });
        Ok((self.views(chat_id, rows).await?, total, next))
    }

    /// The chats the search finds (`search::across_chats`): each with how
    /// many of its messages match and the newest of them.
    pub async fn search_across(&self, query: &str, limit: i64, moderated: &[String]) -> Result<Vec<(String, i64, MessageView)>> {
        let mut out = Vec::new();
        for hit in search::across_chats(&self.store, query, limit.clamp(1, 500), moderated).await? {
            if let Some(view) = self.views(&hit.chat_id, vec![hit.last]).await?.pop() {
                out.push((hit.chat_id, hit.count, view));
            }
        }
        Ok(out)
    }

    /// What a chat has shared in one section, newest first.
    pub async fn shared(&self, chat_id: &str, section: Section, before: Option<i64>, limit: i64) -> Result<Vec<MessageView>> {
        let rows = shared::list(&self.store, chat_id, section, before, limit.clamp(1, 500)).await?;
        self.views(chat_id, rows).await
    }

    /// Views of rows of one chat: the marks and the reactions are read once
    /// for the whole list. Boxed: a view reads a row and what hangs on it
    /// (3 KB of future), and the lists of a chat, the searches and a single
    /// message all await it on the way to a command of the app on the
    /// bridge thread of Android (`command_futures` of the app).
    async fn views(&self, chat_id: &str, rows: Vec<MessageRow>) -> Result<Vec<MessageView>> {
        Box::pin(async move {
            let marks = self.marks(chat_id).await?;
            let ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
            let mut reactions = self.reactions_of(chat_id, &ids, &marks).await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let under = reactions.remove(&r.id).unwrap_or_default();
                out.push(self.message_view(r, &marks, under).await?);
            }
            Ok(out)
        })
        .await
    }

    /// How many messages each section of a chat holds.
    pub async fn shared_counts(&self, chat_id: &str) -> Result<Counts> {
        shared::counts(&self.store, chat_id).await
    }

    /// Whether the newest message `peer` wrote to me in a direct chat
    /// since both keys were here came under NIP-44: the mark «protected»
    /// of the chat is then not shown, whatever this device holds, until a
    /// message of theirs comes under the hybrid seal
    /// (internal/messenger-wire.md §0, «Вид обёртки у сообщения»).
    ///
    /// «Since both keys were here»: dated after this device first took
    /// the key record of my account and the one of `peer` it holds
    /// (`msg_pq_keys.first_seen_at`, the later of the two). What was
    /// written before is history, as weak as it was (decision D5), and
    /// takes nothing away; so is a message whose wrap is not known. With
    /// either key missing there is no mark to take away: `false`.
    pub async fn peer_classical(&self, me: &PubKey, peer: &PubKey) -> Result<bool> {
        if me == peer {
            return Ok(false);
        }
        let (Some(mine), Some(theirs)) = (pq_keys::get(&self.store, me.as_hex()).await?, pq_keys::get(&self.store, peer.as_hex()).await?) else {
            return Ok(false);
        };
        let since = mine.first_seen_at.max(theirs.first_seen_at);
        Ok(repo::last_incoming_seal(&self.store, peer.as_hex(), since).await?.as_deref() == Some(repo::SEAL_CLASSICAL))
    }

    pub async fn message(&self, id: &str) -> Result<Option<MessageView>> {
        match repo::get(&self.store, id).await? {
            Some(r) => {
                let chat_id = r.chat_id.clone();
                Ok(self.views(&chat_id, vec![r]).await?.pop())
            }
            None => Ok(None),
        }
    }

    /// What the peers told of a chat, read once for a whole list.
    async fn marks(&self, chat_id: &str) -> Result<Marks> {
        Ok(Marks {
            peer: chats::parse_dm_chat_id(chat_id).map(|(peer, _)| peer.to_string()),
            reads: receipts::peer_reads(&self.store, chat_id).await?,
            show_read: settings::get_bool(&self.store, crate::notes::KEY_READ_RECEIPTS, true).await?,
            me: self.my_key().await?,
        })
    }

    /// My key: the session's, or the stored identity's while locked. `None`
    /// before there is an identity: then nothing is shown as mine.
    pub(crate) async fn my_key(&self) -> Result<Option<String>> {
        let signer = self.signer.read().unwrap().as_ref().map(Self::me);
        match signer {
            Some(me) => Ok(Some(me)),
            None => Ok(messenger_store::identity::get(&self.store).await?.map(|i| i.pubkey_hex)),
        }
    }

    /// The reactions under messages of one chat, in one read.
    async fn reactions_of(&self, chat_id: &str, ids: &[String], marks: &Marks) -> Result<HashMap<String, Vec<ReactionView>>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        reactions::aggregate_many(&self.store, chat_id, ids, marks.me.as_deref().unwrap_or("")).await
    }

    async fn message_view(&self, r: MessageRow, marks: &Marks, reactions: Vec<ReactionView>) -> Result<MessageView> {
        // A message taken back for everyone or removed for me carries nothing.
        let reactions = if r.deleted_at.is_some() { vec![] } else { reactions };
        let (delivered_at, read_at, seen_by) =
            if r.direction == repo::DIR_OUT && r.content_type != repo::CT_SYSTEM { self.receipts_of(&r, marks).await? } else { (None, None, vec![]) };
        let reply = match &r.reply_to_id {
            Some(id) => repo::get(&self.store, id).await?.filter(|t| !t.is_hidden).map(|t| {
                let deleted = t.deleted_at.is_some();
                ReplyPreview {
                    media: reply_media(&t, deleted),
                    id: t.id,
                    sender_pubkey: t.sender_pubkey,
                    text: t.plain.as_deref().or(t.text.as_deref()).map(preview),
                    deleted,
                    content_type: t.content_type,
                }
            }),
            None => None,
        };
        let queued_at = match (&r.outbox_local_id, r.status == repo::STATUS_QUEUED) {
            (Some(local), true) => messenger_store::outbox::get(&self.store, local).await?.map(|o| o.created_at),
            _ => None,
        };
        let card = match (r.content_type == repo::CT_CONTACT, r.media_json.as_deref()) {
            (true, Some(json)) => self.card_view(json, marks.me.as_deref()).await?,
            _ => None,
        };
        // The one state an approval can name: its version goes with it.
        let version = if r.review == repo::REVIEW_PENDING { Some(repo::version_of(&self.store, &r).await?) } else { None };
        let (kb, pressed) = self.keyboard_view(&r).await?;
        Ok(MessageView { queued_at, delivered_at, read_at, seen_by, reactions, card, version, kb, pressed, ..MessageView::from_row(r, reply) })
    }

    /// A stored card as the UI shows it, with what this side knows of the
    /// person. `None` when the row holds no card.
    async fn card_view(&self, json: &str, me: Option<&str>) -> Result<Option<CardView>> {
        let Ok(card) = serde_json::from_str::<ContactCard>(json) else { return Ok(None) };
        let Some(pk) = PubKey::parse(&card.pubkey) else { return Ok(None) };
        let is_contact = self.contacts.is_contact(&pk).await?;
        let blocked = self.load_relation(&pk).await?.blocked;
        Ok(Some(CardView::new(&card, me == Some(card.pubkey.as_str()), is_contact, blocked)))
    }

    /// The marks of one message of mine. A read mark says delivered too.
    /// With read receipts off, nobody is shown to have read anything.
    async fn receipts_of(&self, r: &MessageRow, marks: &Marks) -> Result<(Option<i64>, Option<i64>, Vec<String>)> {
        match &marks.peer {
            Some(peer) => {
                let mark = marks.reads.iter().find(|(m, _)| m == peer).map(|(_, at)| *at).filter(|at| *at >= r.created_at);
                let delivered = receipts::delivered_at(&self.store, &r.id, peer).await?.or(mark);
                Ok((delivered, mark.filter(|_| marks.show_read), vec![]))
            }
            None => {
                let seen: Vec<&(String, i64)> =
                    marks.reads.iter().filter(|(m, at)| *m != r.sender_pubkey && *at >= r.created_at).collect();
                let newest = seen.iter().map(|(_, at)| *at).max();
                if !marks.show_read {
                    return Ok((newest, None, vec![]));
                }
                Ok((newest, newest, seen.into_iter().map(|(m, _)| m.clone()).collect()))
            }
        }
    }

    /// Where to deliver DMs of the home chat with `peer`, best first.
    pub async fn hints(&self, peer: &PubKey) -> Result<Vec<RelayUrl>> {
        Ok(dm_routes::for_peer(&self.store, peer.as_hex(), None)
            .await?
            .iter()
            .filter_map(|u| RelayUrl::parse(u))
            .collect())
    }

    /// How the peer's copy of something of the chat with `peer` leaves:
    /// to the peer's inbox relays for the home chat, to the relays of its
    /// server for a private chat (`DmPeer::to_peer`), whose inbox lists of
    /// other servers are never asked.
    pub async fn route_to_peer(&self, peer: &DmPeer, event: messenger_core::outbound::WireEvent) -> Result<Outbound> {
        let hints = if peer.is_private() { vec![] } else { self.hints(&peer.key).await? };
        Ok(peer.to_peer(event, hints))
    }

    /// Application time for the next outgoing rumor: never earlier than
    /// the newest message in the chat, so order survives clock skew and
    /// several sends within one second. After the chat was deleted here, it
    /// is later than the deletion, which history sync drops. A row counts no
    /// further than my clock plus the skew (`FLOOR_SKEW_SECS`): the peer's
    /// rows are dated by the peer, and one dated years ahead would move all
    /// I write, my signals too, into the future.
    pub(crate) async fn next_created_at(&self, chat_id: &str) -> Result<i64> {
        let now = self.clock.now().secs();
        let cap = now.saturating_add(crate::relationship::FLOOR_SKEW_SECS);
        let last = repo::last_created_at(&self.store, chat_id).await?.map(|l| l.min(cap));
        let cleared = Some(chats::cleared_at(&self.store, chat_id).await?).filter(|c| *c > 0);
        Ok(match last.max(cleared) {
            Some(last) if last >= now => last + 1,
            _ => now,
        })
    }

    /// The two copies of one rumor of the chat with `peer`, each by the way
    /// of the chat: a private chat's go to its server and nowhere else.
    /// `to`: the keys they are sealed to, asked by the caller before it
    /// dated the message ([`Self::seal_for_message`]).
    #[allow(clippy::too_many_arguments)]
    async fn publish_pair(
        &self,
        keys: &Keys,
        peer: &DmPeer,
        content: &str,
        created_at: i64,
        reply_to: Option<&str>,
        wake: Wake,
        to: &SealTo,
    ) -> Result<(String, String, Outbound, Option<Outbound>)> {
        let w = crate::wrap::wrap_as_to(keys, peer, content, created_at, reply_to, wake, to)?;
        let w = self.wrapped(keys, peer, to, w).await?;
        let wire_id = w.to_peer.id.as_hex().to_string();
        let to_peer = self.route_to_peer(peer, w.to_peer).await?;
        let to_self = w.to_self.map(|event| peer.to_self(event));
        Ok((w.rumor_id.as_hex().to_string(), wire_id, to_peer, to_self))
    }

    /// The keys of a message a person sends, edits or takes back, or of a
    /// file before it is uploaded: when no key of the peer is held the
    /// relays are asked now and the message waits for the answer, a few
    /// seconds at most ([`Ask::Wait`]), and it goes by their word alone
    /// ([`Self::seal_by_word`]). Called before the message is dated, so
    /// that the wait does not part its time from its row.
    pub(crate) async fn seal_for_message(&self, keys: &Keys, peer: &DmPeer) -> Result<SealTo> {
        self.seal_by_word(keys, peer, Ask::Wait).await
    }

    /// The keys of what the app builds on a person's action that is no
    /// message and carries words or a secret all the same — a reaction, a
    /// pressed button, an accept with an invitation, an invitation to a
    /// group: by the word of the relays as a message ([`Self::seal_by_word`]),
    /// asked with [`Ask::Note`]. Inside the turn of the writers of a
    /// relation nothing waits for a relay ([`Ask::Held`]) and the rule is
    /// judged by what is known: whoever builds there asks here first,
    /// before the turn.
    pub async fn seal_for_note(&self, keys: &Keys, peer: &DmPeer) -> Result<SealTo> {
        let ask = if Self::within_turn() { Ask::Held } else { Ask::Note };
        self.seal_by_word(keys, peer, ask).await
    }

    /// [`Self::seal_to`], and the rule «silence is not no record»
    /// (decision D4 as rewritten 2026-12-07, internal/messenger-wire.md
    /// §0): a copy goes under NIP-44 only on the word of the relays.
    ///
    /// - No key of my own account known: the account is one without the
    ///   protection only when the relays said it has no record (in this
    ///   session, as the directory keeps it). Without that word the wrap
    ///   is refused, `pq_own_key_unknown` (`crate::pq::OWN_KEY_UNKNOWN`).
    /// - No key of the peer held, whatever my own account has: NIP-44
    ///   only when the relays said the peer has no record; else refused,
    ///   `pq_peer_key_unknown` (`crate::pq::PEER_KEY_UNKNOWN`). An account
    ///   without a record of its own asks about its peer as any other:
    ///   the peer may have a key, and the wrap to it then goes hybrid.
    ///
    /// A refusal stores nothing and sends nothing, and the directory is
    /// told, so that it keeps asking behind and says when the word came
    /// (`PqDirectory::word_wanted`). Under the gate of the ingress nothing
    /// waits for a relay and nothing is refused, as before.
    async fn seal_by_word(&self, keys: &Keys, peer: &DmPeer, ask: Ask) -> Result<SealTo> {
        let seal = self.seal_to(keys, peer, ask).await?;
        if messenger_core::inbound::gated() {
            return Ok(seal);
        }
        let me = PubKey::parse(&keys.public_key().to_hex()).ok_or_else(|| MessengerError::Crypto("own key".into()))?;
        let directory = self.pq_directory();
        let refused = if seal.me.is_none() && !directory.no_record(&me, &me, None).await? {
            Some(crate::pq::OWN_KEY_UNKNOWN)
        } else if seal.peer.is_none() && peer.key != me && !directory.no_record(&me, &peer.key, peer.server()).await? {
            Some(crate::pq::PEER_KEY_UNKNOWN)
        } else {
            None
        };
        match refused {
            Some(code) => {
                directory.word_wanted(&me, &peer.key, peer.server());
                Err(MessengerError::Invalid(code.into()))
            }
            None => Ok(seal),
        }
    }

    fn me(keys: &Keys) -> String {
        keys.public_key().to_hex()
    }

    /// Store an outgoing plain text message and build its wraps.
    pub async fn prepare_text(&self, keys: &Keys, peer: impl Into<DmPeer>, text: &str, reply_to: Option<&str>) -> Result<Prepared> {
        self.prepare_text_as(keys, peer, text, TextFormat::Plain, reply_to).await
    }

    /// Store an outgoing text message written as `format` and build its wraps.
    pub async fn prepare_text_as(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
    ) -> Result<Prepared> {
        self.prepare_text_with(keys, peer, text, format, reply_to, None).await
    }

    /// A text with the buttons of a bot under it (platform-spec §9.7):
    /// `kb` is held to every limit (`Keyboard::checked`), and a keyboard
    /// over one is refused with its code (`kb_rows`, `kb_label_long`, …)
    /// before anything is stored.
    pub async fn prepare_text_with(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
        kb: Option<&Keyboard>,
    ) -> Result<Prepared> {
        let kb = kb.map(Keyboard::checked).transpose()?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MessengerError::Invalid("message is empty".into()));
        }
        if text.len() > MAX_TEXT_BYTES {
            return Err(MessengerError::Invalid(format!("message is longer than {} KiB", MAX_TEXT_BYTES / 1024)));
        }
        let envelope = Envelope::text(text).with_format(format).with_kb(kb.as_ref());
        self.prepare_visible(keys, peer, envelope, repo::CT_TEXT, Some(text.to_string()), reply_to, KbState::json_of(kb)).await
    }

    /// My first text to the peer with the secret of their invitation (a
    /// code, said to me with their key): the text goes as a request does,
    /// and the accept after it carries the secret, so their device lets
    /// me in and the text lands in an open chat. Refused when the chat is
    /// past a request (`dm_not_a_request`): an invitation opens a chat, it
    /// does not reopen one. Refused with a link in it or past
    /// `MAX_REQUEST_CHARS` (`dm_request_text`): the receiver's gate takes a
    /// stranger's first text plain and short only, and the text may land
    /// there before the accept that would have opened the chat to it.
    pub async fn prepare_request_text(&self, keys: &Keys, peer: impl Into<DmPeer>, text: &str, invite: &str) -> Result<Prepared> {
        crate::relations::check_invite_secret(invite)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MessengerError::Invalid("message is empty".into()));
        }
        if !Self::kind_of_text(text, TextFormat::Plain).is_request_text() {
            return Err(MessengerError::Invalid("dm_request_text".into()));
        }
        let peer = peer.into();
        let chat_id = peer.chat_id();
        let gate = self.gate_outbound(&chat_id, &peer, &Self::me(keys), true).await?;
        if !gate.request {
            return Err(MessengerError::Invalid("dm_not_a_request".into()));
        }
        self.prepare_visible_with(keys, &peer, Envelope::text(text), repo::CT_TEXT, Some(text.to_string()), None, None, Some(invite)).await
    }

    /// Store an outgoing message of any visible type (media uses this).
    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_visible(
        &self,
        keys: &Keys,
        peer: impl Into<DmPeer>,
        envelope: Envelope,
        content_type: &str,
        text: Option<String>,
        reply_to: Option<&str>,
        media_json: Option<String>,
    ) -> Result<Prepared> {
        self.prepare_visible_with(keys, &peer.into(), envelope, content_type, text, reply_to, media_json, None).await
    }

    /// `invite`: the secret that rides on the accept of a request.
    #[allow(clippy::too_many_arguments)]
    async fn prepare_visible_with(
        &self,
        keys: &Keys,
        peer: &DmPeer,
        envelope: Envelope,
        content_type: &str,
        text: Option<String>,
        reply_to: Option<&str>,
        media_json: Option<String>,
        invite: Option<&str>,
    ) -> Result<Prepared> {
        let chat = chats::ensure_dm(&self.store, peer.key.as_hex(), peer.server()).await?;
        if let Some(id) = reply_to {
            match repo::get(&self.store, id).await? {
                Some(t) if t.chat_id == chat.id && !t.is_hidden => {}
                _ => return Err(MessengerError::Invalid("reply target is not in this chat".into())),
            }
        }
        let me_hex = Self::me(keys);
        // A message the gate refuses is refused before anything is asked.
        self.gate_outbound(&chat.id, peer, &me_hex, content_type == repo::CT_TEXT).await?;
        // Before the accept below, so that it finds the key the message found.
        let seal = self.seal_for_message(keys, peer).await?;
        // The question for the key may have waited seconds, and the peer's
        // word may have come meanwhile (their accept): whether the message
        // is a request is read after it, or an open chat would get a
        // request's accept and line.
        let gate = self.gate_outbound(&chat.id, peer, &me_hex, content_type == repo::CT_TEXT).await?;
        // With an invitation the accept carries the secret that opens the
        // door, so it goes first and is dated first: a text that reached
        // the peer before it would be a stranger's text — dropped under
        // «contacts only», a request otherwise. Without one the order is
        // the other way round (below): the text is the request.
        let mut lead = None;
        if gate.request && invite.is_some() {
            lead = Some(self.act_with(keys, peer, crate::relationship::Action::Request, true, invite).await?);
        }
        let content = envelope.encode();
        let format = envelope.format();
        let created_at = self.next_created_at(&chat.id).await?;
        let (id, wire_id, to_peer, to_self) =
            self.publish_pair(keys, peer, &content, created_at, reply_to, Wake::Peer, &seal).await?;
        let card = media_json.as_deref().filter(|_| content_type == repo::CT_CONTACT).and_then(|j| serde_json::from_str(j).ok());
        let line = match card {
            Some(card) => crate::view::card_line(&card),
            None => text.as_deref().map(|t| preview_of(t, format)).unwrap_or_else(|| format!("[{content_type}]")),
        };
        repo::insert_sealed(
            &self.store,
            &NewMessage {
                id: id.clone(),
                chat_id: chat.id.clone(),
                wire_id: Some(wire_id),
                direction: repo::DIR_OUT.into(),
                status: repo::STATUS_QUEUED.into(),
                content_type: content_type.into(),
                text: text.clone(),
                envelope_json: content,
                sender_pubkey: Self::me(keys),
                reply_to_id: reply_to.map(String::from),
                target_id: None,
                created_at,
                is_hidden: false,
                outbox_local_id: None,
                media_json,
            },
            // How its two copies were sealed, kept with the row.
            seal.word(),
        )
        .await?;
        chats::touch(&self.store, &chat.id, created_at, Some(&line), false).await?;
        let message = self.message(&id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        let (mut followups, mut events, mut became_contact) = (Vec::new(), Vec::new(), false);
        let mut followups_first = false;
        // The address book is of the home set: a request in a private chat
        // makes a contact of that chat, not of the book.
        if let Some(result) = lead {
            followups = result.outbounds;
            events = result.events;
            became_contact = !peer.is_private();
            followups_first = true;
        } else if gate.request {
            // The text is stored first, the accept follows it: a request
            // must never arrive as an accept without its message.
            let result = self.act_with(keys, peer, crate::relationship::Action::Request, true, invite).await?;
            followups = result.outbounds;
            events = result.events;
            became_contact = !peer.is_private();
        }
        Ok(Prepared { message, tracking_id: id, to_peer, to_self, followups, followups_first, became_contact, events, expiring: true })
    }

    async fn own_target(&self, keys: &Keys, message_id: &str) -> Result<(MessageRow, DmPeer)> {
        let row = repo::get(&self.store, message_id)
            .await?
            .filter(|r| !r.is_hidden)
            .ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if row.sender_pubkey != Self::me(keys) {
            return Err(MessengerError::Invalid("only your own messages can be changed for everyone".into()));
        }
        if self.gate_enabled() {
            if let Some(peer) = chats::get(&self.store, &row.chat_id).await?.as_ref().and_then(DmPeer::of_row) {
                let r = self.load_relation(&peer).await?;
                if r.blocked || r.peer_signal == crate::relationship::PeerSignal::Blocked {
                    return Err(MessengerError::Invalid("dm_blocked".into()));
                }
            }
        }
        if row.deleted_at.is_some() {
            return Err(MessengerError::Invalid("message is deleted".into()));
        }
        let chat = chats::get(&self.store, &row.chat_id)
            .await?
            .ok_or_else(|| MessengerError::Storage("chat missing".into()))?;
        let peer = DmPeer::of_row(&chat).ok_or_else(|| MessengerError::Storage("chat has no peer".into()))?;
        Ok((row, peer))
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_hidden(
        &self,
        keys: &Keys,
        chat_id: &str,
        id: &str,
        wire_id: &str,
        content_type: &str,
        content: String,
        target: &str,
        created_at: i64,
        seal: &SealTo,
    ) -> Result<()> {
        repo::insert_sealed(
            &self.store,
            &NewMessage {
                id: id.into(),
                chat_id: chat_id.into(),
                wire_id: Some(wire_id.into()),
                direction: repo::DIR_OUT.into(),
                status: repo::STATUS_QUEUED.into(),
                content_type: content_type.into(),
                text: None,
                envelope_json: content,
                sender_pubkey: Self::me(keys),
                reply_to_id: None,
                target_id: Some(target.into()),
                created_at,
                is_hidden: true,
                outbox_local_id: None,
                media_json: None,
            },
            seal.word(),
        )
        .await?;
        Ok(())
    }

    /// Replace the text of one of our messages by plain text.
    pub async fn prepare_edit(&self, keys: &Keys, message_id: &str, text: &str) -> Result<Prepared> {
        self.prepare_edit_as(keys, message_id, text, TextFormat::Plain).await
    }

    /// Replace the text of one of our messages and how it is written,
    /// locally and for the peer.
    pub async fn prepare_edit_as(&self, keys: &Keys, message_id: &str, text: &str, format: TextFormat) -> Result<Prepared> {
        self.prepare_edit_with(keys, message_id, text, format, None).await
    }

    /// Replace the text of one of our messages and its buttons: `kb`
    /// replaces the keyboard (held to its limits as for a new text), none
    /// takes it away.
    pub async fn prepare_edit_with(&self, keys: &Keys, message_id: &str, text: &str, format: TextFormat, kb: Option<&Keyboard>) -> Result<Prepared> {
        let kb = kb.map(Keyboard::checked).transpose()?;
        let text = text.trim();
        if text.is_empty() {
            return Err(MessengerError::Invalid("message is empty".into()));
        }
        if text.len() > MAX_TEXT_BYTES {
            return Err(MessengerError::Invalid("message is too long".into()));
        }
        let (row, peer) = self.own_target(keys, message_id).await?;
        if !editable_row(&row) {
            return Err(MessengerError::Invalid("only text messages and captions can be edited".into()));
        }
        let content = Envelope::edit(message_id, text).with_format(format).with_kb(kb.as_ref()).encode();
        let seal = self.seal_for_message(keys, &peer).await?;
        let created_at = self.next_created_at(&row.chat_id).await?;
        // The peer's phone told of the message; the correction is for the app.
        let (id, wire_id, to_peer, to_self) =
            self.publish_pair(keys, &peer, &content, created_at, None, Wake::Nobody, &seal).await?;
        self.insert_hidden(keys, &row.chat_id, &id, &wire_id, repo::CT_EDIT, content, message_id, created_at, &seal).await?;
        self.apply_edit(message_id, text, format, created_at, kb).await?;
        // The words the message shows now travelled as this edit did.
        repo::note_seal(&self.store, message_id, seal.word()).await?;
        chats::recompute_last(&self.store, &row.chat_id).await?;
        let message = self.message(message_id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        Ok(Prepared { message, tracking_id: id, to_peer, to_self, followups: vec![], followups_first: false, became_contact: false, events: vec![], expiring: false })
    }

    /// Retract one of our messages for everyone.
    pub async fn prepare_delete(&self, keys: &Keys, message_id: &str) -> Result<Prepared> {
        let (row, peer) = self.own_target(keys, message_id).await?;
        let content = Envelope::delete(message_id).encode();
        let seal = self.seal_for_message(keys, &peer).await?;
        let created_at = self.next_created_at(&row.chat_id).await?;
        let (id, wire_id, to_peer, to_self) =
            self.publish_pair(keys, &peer, &content, created_at, None, Wake::Nobody, &seal).await?;
        self.insert_hidden(keys, &row.chat_id, &id, &wire_id, repo::CT_DELETE, content, message_id, created_at, &seal).await?;
        repo::mark_deleted(&self.store, message_id, created_at).await?;
        chats::recompute_last(&self.store, &row.chat_id).await?;
        let message = self.message(message_id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        Ok(Prepared { message, tracking_id: id, to_peer, to_self, followups: vec![], followups_first: false, became_contact: false, events: vec![], expiring: false })
    }

    /// Link a row to the outbox entry that publishes it.
    pub async fn attach_outbox(&self, tracking_id: &str, local_id: &str) -> Result<()> {
        repo::set_outbox_local_id(&self.store, tracking_id, Some(local_id)).await
    }

    /// Outbox id of a failed/queued message, for a manual retry.
    pub async fn outbox_id_for_retry(&self, message_id: &str) -> Result<String> {
        let row = repo::get(&self.store, message_id)
            .await?
            .ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        let id = row.outbox_local_id.ok_or_else(|| MessengerError::Invalid("message was never queued".into()))?;
        repo::set_status(&self.store, message_id, repo::STATUS_QUEUED, None).await?;
        Ok(id)
    }

    /// Pull publish results from the outbox into message statuses.
    /// Returns UI events for every visible message that changed.
    pub async fn sync_statuses(&self) -> Result<Vec<UiEvent>> {
        let (sent, failed) = repo::sync_outbox_status(&self.store).await?;
        let mut events = Vec::new();
        for id in sent.into_iter().chain(failed) {
            if let Some(row) = repo::get(&self.store, &id).await? {
                if !row.is_hidden {
                    events.push(updated(&row.chat_id, &row.id));
                }
            }
        }
        Ok(events)
    }

    // ─── Inbound ────────────────────────────────────────────────────────────

    /// The chat a wrap is of (internal/messenger-wire.md, «Частный чат»):
    /// the private server its rumor names (`srv`); without one, the private
    /// server whose relay it came by, which a client that knows no `srv`
    /// writes to; else the home set (`Some(None)`). A wrap pushed to the
    /// phone names no relay of a server, and goes by its tag alone. `None`:
    /// the rumor names a server this device does not have, so there is no
    /// chat to file it under, and it is dropped; so is a wrap without a tag
    /// that came by the relay of a private server removed on purpose
    /// (`servers::private_of_relay`), never filed at home. A server of my
    /// home set named by the tag is the home chat: what goes there reaches
    /// me there.
    pub async fn server_of_inbound(&self, msg: &DmInbound) -> Result<Option<Option<String>>> {
        if let Some(id) = &msg.srv {
            return Ok(match servers::get(&self.store, id).await? {
                Some(s) if s.is_private() => Some(Some(s.id)),
                Some(_) => Some(None),
                None => {
                    eprintln!("messenger dm: a wrap of a private chat on a server this device does not have, dropped");
                    None
                }
            });
        }
        let url = match &msg.envelope.source {
            EventSource::Relay { url } | EventSource::Sync { url } => url,
            // A wrap of a private chat carries `srv` (above); one replayed
            // from the archive without it is of the home chat.
            EventSource::Server { .. } | EventSource::Archive => return Ok(Some(None)),
        };
        match servers::private_of_relay(&self.store, url.as_str()).await {
            Ok(server) => Ok(Some(server)),
            Err(e) if servers::is_unknown(&e) => {
                eprintln!("messenger dm: a wrap by the relay of a removed server, dropped");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// A wrap of a chat as the ingress opened it, applied in the turn of
    /// the writers of the relations (`Self::in_turn`).
    pub async fn apply_inbound(&self, msg: DmInbound, ctx: &Context) -> Result<Vec<Effect>> {
        self.in_turn(self.apply_inbound_in_turn(msg, ctx)).await
    }

    /// How the wrap that brought `msg` is kept with its row
    /// (`messenger_store::messages`, `seal`). A rumor read again from the
    /// archive says nothing of its wrap. The copy of my own message that
    /// another device of mine sent me says how that copy went, not the
    /// peer's: a hybrid one leaves the message unknown, a NIP-44 one makes
    /// it classical.
    fn seal_of(msg: &DmInbound, from_me: bool) -> &'static str {
        match (&msg.envelope.source, msg.hybrid) {
            (EventSource::Archive, _) => repo::SEAL_UNKNOWN,
            (_, false) => repo::SEAL_CLASSICAL,
            (_, true) if from_me => repo::SEAL_UNKNOWN,
            (_, true) => repo::SEAL_HYBRID,
        }
    }

    /// [`Self::apply_message`], and the word of the mark of the chat when
    /// what the peer's newest message says of its wrap changed with it
    /// ([`UI_EVENT_PQ_PEER_SEAL`]): the first one under NIP-44 after
    /// hybrid ones or none, the first hybrid one after that.
    async fn apply_inbound_in_turn(&self, msg: DmInbound, ctx: &Context) -> Result<Vec<Effect>> {
        let watched = msg.rumor_kind != KIND_OWN_RUMOR
            && msg.rumor_kind != KIND_PEER_NOTE_RUMOR
            && msg.sender != ctx.my_pubkey
            && Self::seal_of(&msg, false) != repo::SEAL_UNKNOWN;
        if !watched {
            return self.apply_message(msg, ctx).await;
        }
        let (me, peer) = (ctx.my_pubkey.clone(), msg.sender.clone());
        let before = self.peer_classical(&me, &peer).await?;
        let mut effects = self.apply_message(msg, ctx).await?;
        let after = self.peer_classical(&me, &peer).await?;
        if before != after {
            effects.push(Effect::Emit(UiEvent {
                name: UI_EVENT_PQ_PEER_SEAL.into(),
                payload: serde_json::json!({ "peer": peer.as_hex(), "classical": after }),
            }));
        }
        Ok(effects)
    }

    async fn apply_message(&self, msg: DmInbound, ctx: &Context) -> Result<Vec<Effect>> {
        let me = &ctx.my_pubkey;
        let from_me = &msg.sender == me;
        // Of a key the network bans nothing is taken: no message, no
        // request, no signal, no edit, no note, no accept by an invitation.
        // Nothing is stored, so nothing is shown when the ban lifts either;
        // what came before the ban stays as it was.
        if !from_me && self.is_banned(&msg.sender).await? {
            return Ok(vec![]);
        }
        // Which chat it is of: the home one, or a private server's.
        let Some(server) = self.server_of_inbound(&msg).await? else { return Ok(vec![]) };
        // A note of my other device: not a message of any chat.
        if msg.rumor_kind == KIND_OWN_RUMOR {
            if !from_me || msg.recipients.iter().any(|p| p != me) {
                return Ok(vec![]);
            }
            let Ok(envelope) = Envelope::parse(&msg.content) else { return Ok(vec![]) };
            return self.apply_own(&msg, &envelope).await;
        }
        // A note between the peer and me: not a message of the chat either.
        if msg.rumor_kind == KIND_PEER_NOTE_RUMOR {
            return self.apply_peer_note(&msg, ctx, server.as_deref()).await;
        }
        let peer = if from_me {
            msg.recipients.iter().find(|p| *p != me).cloned().unwrap_or_else(|| me.clone())
        } else {
            msg.sender.clone()
        };
        let peer = DmPeer::on(peer, server.as_deref());
        let historical = msg.created_at < ctx.session_started_at
            || matches!(msg.envelope.source, EventSource::Sync { .. } | EventSource::Archive);
        // The chat row is made only when something visible lands in it, so
        // a copy, a dropped message or a hidden row does not bring back a
        // chat deleted here.
        let chat_id = peer.chat_id();
        let id = msg.rumor_id.as_hex().to_string();
        let mut effects: Vec<Effect> = Vec::new();
        // Sealed by the pinned bot of Veydan Cloud, in its home chat.
        let from_bot = !from_me && self.is_bot_chat(&peer);

        // Other NIP-17 clients send bare text; read it as a text message.
        let mut envelope = Envelope::parse(&msg.content).unwrap_or_else(|_| Envelope::text(&msg.content));
        let mut card_line = None;
        let (content_type, text, hidden, target, media_json): (String, Option<String>, bool, Option<String>, Option<String>) =
            match envelope.t.as_str() {
                // A card that is no card is dropped; one about somebody else
                // loses its phone here, before anything keeps it.
                T_CONTACT => {
                    let Some(card) = crate::cards::received_card(&envelope, msg.sender.as_hex()) else { return Ok(vec![]) };
                    card_line = Some(crate::view::card_line(&card));
                    (repo::CT_CONTACT.into(), None, false, None, Some(card.to_json().to_string()))
                }
                // The buttons under it: of mine, of a bot, or of a key not
                // known yet; a person's are dropped here (`crate::keyboard`).
                T_TEXT => (
                    repo::CT_TEXT.into(),
                    envelope.as_text().map(String::from),
                    false,
                    None,
                    self.kb_json_to_keep(&envelope, &msg.sender, from_me).await?,
                ),
                T_EDIT => (repo::CT_EDIT.into(), None, true, envelope.str_field("target").map(String::from), None),
                T_DELETE => (repo::CT_DELETE.into(), None, true, envelope.str_field("target").map(String::from), None),
                // The bot is approved by the build, not by a signal: what
                // its key says of the relationship changes nothing, so the
                // key alone never makes a mutual contact.
                T_CONTROL if from_bot => return Ok(vec![]),
                T_CONTROL => (repo::CT_CONTROL.into(), None, true, None, None),
                T_MEDIA => (
                    repo::CT_MEDIA.into(),
                    envelope.str_field("caption").map(String::from),
                    false,
                    None,
                    Some(crate::media::received_media_json(&envelope)),
                ),
                // Any other envelope of the bot is a card: kept as it was
                // read, without a text of its own.
                _ if from_bot => {
                    (repo::CT_BOT_CARD.into(), None, false, None, Some(serde_json::to_string(&BotCard::read(&envelope))?))
                }
                // Any other type is kept as `unknown`, its own name only in
                // the stored envelope: the name is the sender's free text,
                // of any length, and the list of chats shows it. Names only
                // this side writes go the same way: nobody sends a system
                // line or a card of the bot.
                _ => (repo::CT_FOREIGN.into(), envelope.str_field("text").map(String::from), false, None, None),
            };
        // A card is kept as it was checked, the envelope too.
        let content = match (&card_line, &media_json) {
            (Some(_), Some(json)) => {
                envelope = Envelope::contact(serde_json::from_str(json)?);
                envelope.encode()
            }
            _ => msg.content.clone(),
        };
        // A deleted chat stays deleted: what it held (re-synced history, a
        // re-wrapped copy) is not taken again, nor my copies written up to
        // the deletion (from my other devices too), nor the peer's up to
        // the newest of theirs it held (`peer_upto`: a new device of mine
        // has no ids to go by). One of theirs dated after that is new,
        // whatever their clock says. A signal still counts for the
        // relationship (one this device never saw); its line, dated
        // before, is not shown.
        if content_type != repo::CT_CONTROL {
            let (cleared_at, peer_upto) = chats::tombstone(&self.store, &chat_id).await?;
            let at = msg.created_at.secs();
            if (from_me && at <= cleared_at) || (!from_me && at <= peer_upto) || chats::was_deleted(&self.store, &id).await? {
                return Ok(vec![]);
            }
        }

        // An accept with an invitation of mine is heard from any key, known
        // here or not: the secret is my word, given out by me. Judged once
        // per wrap (a copy of one stored here, or of one refused lately, is
        // not a second guess), and before anything of the peer is stored:
        // a wrong secret leaves nothing behind but its cost to the budget
        // (`redeem_invite`).
        let mut invited = false;
        if !from_me && content_type == repo::CT_CONTROL {
            if let Some(secret) = envelope.control_invite() {
                if repo::get(&self.store, &id).await?.is_none() {
                    let (admitted, fx) = self.redeem_invite(&peer, secret, &id).await?;
                    invited = admitted.is_some();
                    effects.extend(fx);
                }
            }
        }
        // A signal, an edit or a delete of a key that is not heard leaves
        // nothing behind: decided before the row, not after it.
        if !from_me && hidden && !invited && !self.hears_hidden(&chat_id, &peer, &content_type, self.enforced(&peer, historical).await?).await? {
            return Ok(effects);
        }
        // Relationship gate for regular messages of the peer. A copy of
        // something already stored skips it and dedups below.
        let mut held = false;
        let mut regate = false;
        if !from_me && !hidden && repo::get(&self.store, &id).await?.is_none() {
            let kind = Self::kind_of(&content_type, text.as_deref(), envelope.format());
            match self.gate_inbound(&chat_id, &peer, msg.created_at.secs(), historical, kind).await? {
                InboundGate::Pass { effects: mut e, regate: r } => {
                    effects.append(&mut e);
                    regate = r;
                }
                InboundGate::Hold => held = true,
                InboundGate::Drop => return Ok(vec![]),
            }
        }

        let seal = Self::seal_of(&msg, from_me);
        let inserted = repo::insert_sealed(
            &self.store,
            &NewMessage {
                id: id.clone(),
                chat_id: chat_id.clone(),
                wire_id: Some(msg.envelope.wire_id.as_hex().to_string()),
                direction: if from_me { repo::DIR_OUT.into() } else { repo::DIR_IN.into() },
                status: if from_me { repo::STATUS_SENT.into() } else { repo::STATUS_RECEIVED.into() },
                content_type: content_type.clone(),
                text: text.clone(),
                envelope_json: content,
                sender_pubkey: msg.sender.as_hex().to_string(),
                // A card answers nothing: a quote above it would be free
                // text of the sender inside the app's own words.
                reply_to_id: if content_type == repo::CT_BOT_CARD { None } else { msg.reply_to.as_ref().map(|e| e.as_hex().to_string()) },
                target_id: target.clone(),
                created_at: msg.created_at.secs(),
                is_hidden: hidden || held,
                outbox_local_id: None,
                media_json,
            },
            seal,
        )
        .await?;

        if !inserted {
            // Another wrap of a message held: its words travelled as this
            // one did too. A copy under NIP-44 makes the row classical; a
            // hybrid one names a row nothing was known of (history from
            // the archive whose wrap a relay brings now).
            let resealed = match repo::get(&self.store, &id).await? {
                Some(row) if row.chat_id == chat_id && row.sender_pubkey == msg.sender.as_hex() => {
                    repo::note_seal(&self.store, &id, seal).await?.then_some(row)
                }
                _ => None,
            };
            let resealed: Vec<Effect> =
                resealed.filter(|r| !r.is_hidden).map(|row| Effect::Emit(updated(&row.chat_id, &id))).into_iter().collect();
            // A copy of a row whose landing never happened (the process was
            // killed between the two writes): the row is there, the chat
            // has no word of it. This copy lands it, once: after it the
            // chat is at the row or past it.
            if let Some(row) = repo::get(&self.store, &id).await?.filter(|r| r.chat_id == chat_id) {
                if self.landing_lost(&row).await? {
                    return self
                        .land(Landing {
                            chat_id: &chat_id,
                            peer: &peer,
                            id: &id,
                            envelope: &envelope,
                            content_type: &row.content_type,
                            text: row.text.as_deref(),
                            card_line,
                            sender: &msg.sender,
                            at: row.created_at,
                            from_me,
                            historical,
                            waited: messenger_core::inbound::waited(),
                        })
                        .await;
                }
            }
            // Another copy of something we already hold. Our own self-copy
            // coming back proves a relay stored it, but not that the peer's
            // copy left: a message the outbox tracks follows the outbox.
            // One it does not (written on another device of mine) is sent.
            if from_me {
                if let Some(row) = repo::get(&self.store, &id).await? {
                    let waiting = row.status == repo::STATUS_QUEUED || row.status == repo::STATUS_FAILED;
                    if waiting && row.outbox_local_id.is_none() {
                        repo::set_status(&self.store, &id, repo::STATUS_SENT, None).await?;
                        if !row.is_hidden {
                            return Ok(vec![Effect::Emit(updated(&row.chat_id, &id))]);
                        }
                    }
                }
            }
            return Ok(resealed);
        }
        // Old news to the peer (history on a new login): no receipt, ever.
        if !from_me && !hidden && msg.created_at.secs() < self.clock.now().secs() - crate::notes::RECEIPT_WINDOW_SECS {
            receipts::set_acked(&self.store, &id, msg.created_at.secs()).await?;
        }
        // Held: nothing shows, no chat is made; a later end of the episode
        // may show it (`regate`). The wrap counts as seen, as for a drop.
        if held {
            dm_held::hold(&self.store, &id, &chat_id, msg.created_at.secs()).await?;
            return Ok(vec![]);
        }

        if content_type == repo::CT_CONTROL {
            let action = envelope.str_field("action").map(String::from);
            effects.extend(
                self.on_control(&chat_id, &id, &peer, from_me, action.as_deref(), msg.created_at.secs(), historical, invited)
                    .await?,
            );
            return Ok(effects);
        }
        if hidden {
            let Some(target) = target else { return Ok(vec![]) };
            let kb = self.kb_to_keep(&envelope, &msg.sender, from_me).await?;
            return self.apply_change(&chat_id, &peer, &content_type, &target, &msg, text_of(&envelope), envelope.format(), kb, from_me).await;
        }

        effects.extend(
            self.land(Landing {
                chat_id: &chat_id,
                peer: &peer,
                id: &id,
                envelope: &envelope,
                content_type: &content_type,
                text: text.as_deref(),
                card_line,
                sender: &msg.sender,
                at: msg.created_at.secs(),
                from_me,
                historical,
                waited: messenger_core::inbound::waited(),
            })
            .await?,
        );
        // A card is in the chat now; the module `cloud` hears of it once,
        // when it is news (a copy never gets here, restored history is not
        // news): its banners are for what happens now.
        if content_type == repo::CT_BOT_CARD && self.is_news(msg.created_at.secs(), historical) {
            effects.push(crate::botcard::card_event(&msg, &envelope));
        }
        // The floor went up under this message (the end of an episode that
        // waited for it): a held one above it may be the new request.
        if regate {
            effects.extend(self.regate(&chat_id, &peer, !historical).await?);
        }
        // Their text owed my accept (it came over my quiet add): it goes
        // now that the text is stored, so it is dated after it.
        if !from_me && !historical {
            effects.extend(self.pay_confirm(&peer).await?);
        }
        Ok(effects)
    }

    /// Whether a stored visible row was never landed: its chat is not there,
    /// or is behind it. A row the chat counts (shown, not taken back) moves
    /// the chat to its time when it lands (`land`), so only an interrupted
    /// landing leaves it so.
    async fn landing_lost(&self, row: &MessageRow) -> Result<bool> {
        let shown = !row.is_hidden
            && row.deleted_at.is_none()
            && row.mod_state.is_empty()
            && row.review != "pending"
            && !matches!(row.content_type.as_str(), repo::CT_CONTROL | repo::CT_EDIT | repo::CT_DELETE | repo::CT_SYSTEM);
        if !shown {
            return Ok(false);
        }
        Ok(match chats::get(&self.store, &row.chat_id).await? {
            None => true,
            Some(c) => c.last_message_at.is_none_or(|at| at < row.created_at),
        })
    }

    /// Show a stored visible row: what overtook it, the chat row and its
    /// preview, the event and the notification. For a message as it comes
    /// and for a held one the gate lets through later, alike.
    async fn land(&self, l: Landing<'_>) -> Result<Vec<Effect>> {
        let Landing { chat_id, peer, id, envelope, content_type, text, card_line, sender, at, from_me, historical, waited } = l;
        let mut effects = Vec::new();
        // Edits or a delete that overtook this message on the wire. A text
        // of the peer is judged as an edit coming now (`apply_change`): the
        // one message of a stranger holds no more than it was let in with.
        for p in repo::pending_for_target(&self.store, id).await? {
            if p.sender_pubkey != sender.as_hex() || p.created_at < at {
                continue;
            }
            match p.content_type.as_str() {
                repo::CT_EDIT if editable_type(content_type) => {
                    let edit = Envelope::parse(&p.envelope_json).ok();
                    let format = edit.as_ref().map(Envelope::format).unwrap_or_default();
                    let t = edit.as_ref().and_then(text_of);
                    if let Some(t) = t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t.len() <= MAX_TEXT_BYTES) {
                        if from_me || self.edit_allowed(peer, &t, format).await? {
                            let kb = match &edit {
                                Some(e) => self.kb_to_keep(e, sender, from_me).await?,
                                None => None,
                            };
                            self.apply_edit(id, &t, format, p.created_at, kb).await?;
                            // As the edit that overtook it came (its own row keeps how).
                            repo::note_seal(&self.store, id, &p.seal).await?;
                        }
                    }
                }
                // A card of the bot is not taken back (`apply_change`).
                repo::CT_DELETE if content_type != repo::CT_BOT_CARD => repo::mark_deleted(&self.store, id, p.created_at).await?,
                _ => {}
            }
        }
        // Removed for me on another device before it came here.
        let hidden_before = self.hide_if_hidden(id).await?;

        let line = if let Some(line) = card_line {
            line
        } else if content_type == repo::CT_MEDIA {
            let name = envelope.str_field("name").unwrap_or("file");
            format!("📎 {}", text.map(|t| preview_of(t, envelope.format())).unwrap_or_else(|| name.to_string()))
        } else {
            text.map(|t| preview_of(t, envelope.format())).unwrap_or_else(|| format!("[{content_type}]"))
        };
        let live_incoming = !from_me && !historical;
        let floor = self.unread_floor.load(Ordering::SeqCst);
        // A message whose wrap waited for the secret of the account was
        // never shown, however old its date and whatever the device was
        // doing then: not read, as one that comes now. It rings nothing
        // (it is history below); the round that opened it tells how many
        // landed (`pq.opened`).
        let late = waited && !from_me && !hidden_before;
        let counts_unread = !from_me && !hidden_before && (live_incoming || waited || (floor >= 0 && at >= floor));
        if late {
            messenger_core::inbound::waited_landed();
        }
        chats::ensure_dm(&self.store, peer.key.as_hex(), peer.server()).await?;
        chats::touch(&self.store, chat_id, at, Some(&line), counts_unread).await?;
        chats::recompute_last(&self.store, chat_id).await?;
        if from_me {
            effects.extend(self.read_elsewhere(chat_id, at).await?);
        }

        let view = self.message(id).await?.ok_or_else(|| MessengerError::Storage("message vanished".into()))?;
        effects.push(Effect::Emit(UiEvent {
            name: UI_EVENT_DM_MESSAGE.into(),
            payload: serde_json::json!({ "chat_id": chat_id, "message": view, "historical": historical }),
        }));
        if !from_me {
            if let Some(c) = self.chat(chat_id).await? {
                if c.mode == "request_received" {
                    // A request of a stranger is told by its queue, not by
                    // a notification: the queue is counted again, and kept
                    // to its size.
                    effects.push(Effect::Emit(self.request_event(&peer.key).await?));
                    effects.extend(self.cap_requests(self.clock.now().secs()).await?);
                } else if live_incoming && !view.deleted && !c.is_muted {
                    // A card of the bot is worded by the app where it is
                    // shown; nothing of its envelope goes into a notification.
                    let body = if content_type == repo::CT_BOT_CARD { None } else { crate::body::body_of(envelope) };
                    effects.push(Effect::Notify(Notice {
                        title: c.title,
                        body,
                        chat_id: Some(chat_id.to_string()),
                        sender: Some(peer.key.as_hex().to_string()),
                        request: false,
                    }));
                }
            }
        }
        Ok(effects)
    }

    /// A held row of the peer, made visible by the gate: shown as it would
    /// have been when it came. `live` = the end of the episode that lets it
    /// through came with the running session.
    pub(crate) async fn land_row(&self, row: MessageRow, live: bool) -> Result<Vec<Effect>> {
        let Some(sender) = PubKey::parse(&row.sender_pubkey) else { return Ok(vec![]) };
        // Held in the chat it came to: the home one or a private one.
        let Some(chat) = DmPeer::of_chat(&row.chat_id) else { return Ok(vec![]) };
        let peer = chat.with_key(sender.clone());
        // Stored as `apply_inbound` checked it: bare text of other clients
        // as it came, a card as it was cleaned.
        let envelope = Envelope::parse(&row.envelope_json).unwrap_or_else(|_| Envelope::text(&row.envelope_json));
        let card_line = if row.content_type == repo::CT_CONTACT {
            crate::cards::received_card(&envelope, sender.as_hex()).map(|c| crate::view::card_line(&c))
        } else {
            None
        };
        self.land(Landing {
            chat_id: &row.chat_id,
            peer: &peer,
            id: &row.id,
            envelope: &envelope,
            content_type: &row.content_type,
            text: row.text.as_deref(),
            card_line,
            sender: &sender,
            at: row.created_at,
            from_me: false,
            historical: !live,
            waited: false,
        })
        .await
    }

    /// An edit or delete arrived: apply it when the target is here and
    /// belongs to the same author. Otherwise the hidden row waits. The
    /// peer's new text is held to what the gate lets them say
    /// (`edit_allowed`); my own, from another device, to the length alone.
    #[allow(clippy::too_many_arguments)]
    async fn apply_change(
        &self,
        chat_id: &str,
        peer: &DmPeer,
        content_type: &str,
        target: &str,
        msg: &DmInbound,
        new_text: Option<String>,
        format: TextFormat,
        kb: Option<Keyboard>,
        from_me: bool,
    ) -> Result<Vec<Effect>> {
        let Some(row) = repo::get(&self.store, target).await? else { return Ok(vec![]) };
        if row.is_hidden || row.chat_id != chat_id || row.sender_pubkey != msg.sender.as_hex() {
            return Ok(vec![]);
        }
        if row.deleted_at.is_some() {
            return Ok(vec![]);
        }
        let at = msg.created_at.secs();
        match content_type {
            // Text and captions only: a card or a sticker has no text to replace.
            repo::CT_EDIT if !editable_type(&row.content_type) => return Ok(vec![]),
            repo::CT_EDIT => {
                // Last edit wins; an older edit replayed later changes nothing.
                if row.edited_at.is_some_and(|e| e > at) {
                    return Ok(vec![]);
                }
                let Some(t) = new_text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t.len() <= MAX_TEXT_BYTES) else {
                    return Ok(vec![]);
                };
                if !from_me && !self.edit_allowed(peer, &t, format).await? {
                    return Ok(vec![]);
                }
                // The buttons go with the edit, in the same write:
                // replaced, or taken away when it has none; my press is
                // forgotten.
                self.apply_edit(target, &t, format, at, kb).await?;
                // The words the message shows now travelled as the edit did.
                repo::note_seal(&self.store, target, Self::seal_of(msg, from_me)).await?;
            }
            // A card of the bot is not a message its sender takes back: the
            // bot never does, and whoever holds its key would silence the
            // one card that asks «это не я» with it. I may still remove it
            // for myself (`delete_local`).
            repo::CT_DELETE if row.content_type == repo::CT_BOT_CARD => return Ok(vec![]),
            repo::CT_DELETE => repo::mark_deleted(&self.store, target, at).await?,
            _ => return Ok(vec![]),
        }
        chats::recompute_last(&self.store, chat_id).await?;
        Ok(vec![Effect::Emit(updated(chat_id, target))])
    }
}

/// Rows whose text an `edit` may replace: a message or a caption.
pub fn editable_type(content_type: &str) -> bool {
    matches!(content_type, repo::CT_TEXT | repo::CT_MEDIA)
}

/// Whether my own row may be edited now. A caption is the text of a media
/// row, but not while the file uploads: the placeholder gets a new id once
/// the file is up, so nobody would ever see the one an edit names.
pub fn editable_row(row: &MessageRow) -> bool {
    match row.content_type.as_str() {
        repo::CT_TEXT => true,
        repo::CT_MEDIA => {
            row.wire_id.is_some() && row.status != repo::STATUS_UPLOADING && row.status != repo::STATUS_FAILED
        }
        _ => false,
    }
}

fn text_of(e: &Envelope) -> Option<String> {
    e.str_field("text").map(String::from)
}

/// What a quote of a media message says of it: kind, name, length. Not the
/// paths and keys of the row. Nothing for a deleted one.
fn reply_media(t: &MessageRow, deleted: bool) -> Option<serde_json::Value> {
    if deleted || t.content_type != repo::CT_MEDIA {
        return None;
    }
    let full: serde_json::Value = serde_json::from_str(t.media_json.as_deref()?).ok()?;
    let mut out = serde_json::Map::new();
    for key in ["kind", "name", "duration_ms"] {
        if let Some(v) = full.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    // The small preview of a photo or a video (at most 16 KB, checked when it
    // came), so the quote shows the picture, not only the word for it.
    let kind = full.get("kind").and_then(|v| v.as_str());
    if matches!(kind, Some("image" | "video" | "circle")) {
        if let Some(thumb) = full.get("thumb").and_then(|v| v.as_str()).filter(|t| quotable_thumb(t)) {
            out.insert("thumb".into(), thumb.into());
        }
    }
    Some(out.into())
}

/// A preview fit for a quote: base64 of a JPEG (it starts with FF D8 FF,
/// "/9j/" in base64) no longer than the media crate lets one travel (16 KB).
/// The dm crate does not depend on the media crate, so the check is repeated
/// here in its cheap form; the UI shows it only as an image.
fn quotable_thumb(thumb: &str) -> bool {
    const MAX_B64: usize = (16 * 1024usize).div_ceil(3) * 4;
    thumb.len() <= MAX_B64 && thumb.starts_with("/9j/") && thumb.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
}

pub(crate) fn updated(chat_id: &str, message_id: &str) -> UiEvent {
    UiEvent {
        name: UI_EVENT_DM_UPDATED.into(),
        payload: serde_json::json!({ "chat_id": chat_id, "message_id": message_id }),
    }
}

#[cfg(test)]
mod tests {
    use crate::view::MdBlock;
    use crate::wrap::wrap;
    use super::*;
    use messenger_core::inbound::Envelope as WireEnvelope;
    use messenger_core::outbound::WireEvent;
    use messenger_core::{EventId, Timestamp};
    use nostr::nips::nip59::UnwrappedGift;
    use nostr::prelude::Event;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp(self.0.load(Ordering::SeqCst))
        }
    }

    /// One participant: own store, own keys.
    struct Party {
        keys: Keys,
        dm: DmService,
        contacts: ContactService,
        clock: Arc<TestClock>,
        session_started_at: i64,
    }

    impl Party {
        async fn new() -> Self {
            Self::with_keys(Keys::generate()).await
        }

        async fn with_keys(keys: Keys) -> Self {
            let store = Store::open_in_memory().await.unwrap();
            let profiles = ProfileService::new(store.clone());
            let contacts = ContactService::new(store.clone(), profiles.clone());
            let clock = Arc::new(TestClock(AtomicI64::new(1_000_000)));
            let dm = DmService::new(store, contacts.clone(), profiles, clock.clone());
            dm.set_gate(false);
            Self { keys, dm, contacts, clock, session_started_at: 999_000 }
        }

        fn pk(&self) -> PubKey {
            PubKey::parse(&self.keys.public_key().to_hex()).unwrap()
        }

        fn ctx(&self) -> Context {
            Context { my_pubkey: self.pk(), session_started_at: Timestamp(self.session_started_at), clock: self.clock.clone() }
        }

        /// Open a wrap the way ingress does and hand it to the service.
        async fn receive(&self, event: &WireEvent) -> Vec<Effect> {
            self.receive_from(event, false).await
        }

        async fn receive_from(&self, event: &WireEvent, via_sync: bool) -> Vec<Effect> {
            self.receive_by(event, "wss://r.example", via_sync).await
        }

        /// As it comes by the relay `url`.
        async fn receive_by(&self, event: &WireEvent, url: &str, via_sync: bool) -> Vec<Effect> {
            self.receive_wrapped(event, url, via_sync, false).await
        }

        /// As it comes by the relay `url`, its wrap told as the ingress
        /// tells it (`hybrid`).
        async fn receive_wrapped(&self, event: &WireEvent, url: &str, via_sync: bool, hybrid: bool) -> Vec<Effect> {
            let ev: Event = serde_json::from_value(event.json.clone()).unwrap();
            let u = UnwrappedGift::from_gift_wrap(&self.keys, &ev).expect("addressed to this party");
            let mut rumor = u.rumor.clone();
            rumor.ensure_id();
            let url = RelayUrl::parse(url).unwrap();
            let srv = rumor
                .tags
                .iter()
                .filter(|t| t.kind() == messenger_core::envelope::TAG_SERVER)
                .filter_map(|t| t.as_slice().get(1).cloned())
                .next();
            let msg = DmInbound {
                srv,
                envelope: WireEnvelope {
                    wire_id: event.id.clone(),
                    source: if via_sync { EventSource::Sync { url } } else { EventSource::Relay { url } },
                    wire_created_at: Timestamp(ev.created_at.as_secs() as i64),
                },
                rumor_id: EventId::parse(&rumor.id.unwrap().to_hex()).unwrap(),
                sender: PubKey::parse(&u.sender.to_hex()).unwrap(),
                recipients: rumor
                    .tags
                    .iter()
                    .filter(|t| t.kind() == "p")
                    .filter_map(|t| t.as_slice().get(1))
                    .filter_map(|s| PubKey::parse(s))
                    .collect(),
                created_at: Timestamp(rumor.created_at.as_secs() as i64),
                content: rumor.content.clone(),
                reply_to: rumor
                    .tags
                    .iter()
                    .filter(|t| t.kind() == "e")
                    .filter_map(|t| t.as_slice().get(1))
                    .filter_map(|s| EventId::parse(s))
                    .next(),
                rumor_kind: rumor.kind.as_u16(),
                hybrid,
            };
            self.dm.apply_inbound(msg, &self.ctx()).await.unwrap()
        }
    }

    fn peer_event(p: &Prepared) -> WireEvent {
        match &p.to_peer {
            Outbound::PublishToInbox { event, .. } => event.clone(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn self_event(p: &Prepared) -> WireEvent {
        match p.to_self.as_ref().expect("self copy") {
            Outbound::PublishOwn { event } => event.clone(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn names(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .map(|e| match e {
                Effect::Emit(u) => u.name.clone(),
                Effect::Notify { .. } => "notify".into(),
                Effect::Send(_) => "send".into(),
            })
            .collect()
    }

    #[tokio::test]
    async fn conversation_both_ways_with_reply_and_unread() {
        let alice = Party::new().await;
        let bob = Party::new().await;

        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "  hello bob ", None).await.unwrap();
        assert_eq!(p.message.text.as_deref(), Some("hello bob"));
        assert_eq!(p.message.status, "queued");
        assert_eq!(p.message.direction, "out");

        let fx = bob.receive(&peer_event(&p)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify"]);
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        assert_eq!(chat.unread, 1);
        assert_eq!(chat.last_preview.as_deref(), Some("hello bob"));
        let msgs = bob.dm.messages(&chat.id, None, 50).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, p.message.id, "same id on both sides");
        assert_eq!(msgs[0].direction, "in");

        // Same wrap from a second relay: nothing happens.
        assert!(bob.receive(&peer_event(&p)).await.is_empty());
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 1);

        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let r = bob.dm.prepare_text(&bob.keys, &alice.pk(), "hi alice", Some(&p.message.id)).await.unwrap();
        assert_eq!(r.message.reply_to.as_ref().unwrap().text.as_deref(), Some("hello bob"));
        alice.receive(&peer_event(&r)).await;
        let a_chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        let a_msgs = alice.dm.messages(&a_chat.id, None, 50).await.unwrap();
        assert_eq!(a_msgs.iter().map(|m| m.text.clone().unwrap()).collect::<Vec<_>>(), vec!["hello bob", "hi alice"]);
        assert_eq!(a_msgs[1].reply_to.as_ref().unwrap().id, p.message.id);
        assert_eq!(a_chat.unread, 1);
        alice.dm.mark_read(&a_chat.id).await.unwrap();
        assert_eq!(alice.dm.total_unread().await.unwrap(), 0);

        assert!(alice.dm.prepare_text(&alice.keys, &bob.pk(), "x", Some(&"00".repeat(32))).await.is_err(), "unknown reply target");
        assert!(alice.dm.prepare_text(&alice.keys, &bob.pk(), "   ", None).await.is_err());
        let huge = "a".repeat(MAX_TEXT_BYTES + 1);
        assert!(alice.dm.prepare_text(&alice.keys, &bob.pk(), &huge, None).await.is_err());
    }

    #[tokio::test]
    async fn created_at_is_monotonic_within_a_chat() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let mut last = 0;
        for i in 0..5 {
            let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), &format!("m{i}"), None).await.unwrap();
            assert!(p.message.created_at > last, "strictly increasing within one second");
            last = p.message.created_at;
        }
        // A peer message from the "future" (a clock skew within the allowed
        // one) pushes ours after it.
        bob.clock.0.store(1_000_200, Ordering::SeqCst);
        let ahead = bob.dm.prepare_text(&bob.keys, &alice.pk(), "from the future", None).await.unwrap();
        alice.receive(&peer_event(&ahead)).await;
        let next = alice.dm.prepare_text(&alice.keys, &bob.pk(), "after", None).await.unwrap();
        assert!(next.message.created_at > ahead.message.created_at);
        let chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        let texts: Vec<_> = alice.dm.messages(&chat.id, None, 50).await.unwrap().into_iter().map(|m| m.text.unwrap()).collect();
        assert_eq!(texts.last().unwrap(), "after");
    }

    #[tokio::test]
    async fn edit_and_delete_reach_the_peer_and_forgeries_do_not() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "frist", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;

        let e = alice.dm.prepare_edit(&alice.keys, &p.message.id, "first").await.unwrap();
        assert_eq!(e.message.text.as_deref(), Some("first"));
        assert!(e.message.edited_at.is_some());
        assert_ne!(e.tracking_id, p.message.id);
        assert_eq!(names(&bob.receive(&peer_event(&e)).await), vec!["dm.updated"]);
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let m = &bob.dm.messages(&chat.id, None, 50).await.unwrap()[0];
        assert_eq!(m.text.as_deref(), Some("first"));
        assert!(m.edited_at.is_some());
        assert_eq!(chat.last_preview.as_deref(), Some("first"));
        assert_eq!(chat.unread, 1, "an edit is not a new message");

        // Bob cannot edit or delete Alice's message.
        assert!(bob.dm.prepare_edit(&bob.keys, &p.message.id, "hacked").await.is_err());
        let forged = wrap(&bob.keys, alice.pk(), &Envelope::edit(&p.message.id, "hacked").encode(), 1_000_100, None).unwrap();
        assert!(alice.receive(&forged.to_peer).await.is_empty());
        let a_chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        assert_eq!(alice.dm.messages(&a_chat.id, None, 50).await.unwrap()[0].text.as_deref(), Some("first"));

        let d = alice.dm.prepare_delete(&alice.keys, &p.message.id).await.unwrap();
        assert!(d.message.deleted && d.message.text.is_none());
        bob.receive(&peer_event(&d)).await;
        let m = &bob.dm.messages(&chat.id, None, 50).await.unwrap()[0];
        assert!(m.deleted && m.text.is_none());
        assert!(bob.dm.open_chat(&alice.pk()).await.unwrap().last_preview.is_none());
        assert!(alice.dm.prepare_edit(&alice.keys, &p.message.id, "again").await.is_err(), "deleted stays deleted");

        // Bob may hide it locally regardless.
        let p2 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "second", None).await.unwrap();
        bob.receive(&peer_event(&p2)).await;
        bob.dm.delete_local(&p2.message.id).await.unwrap();
        assert!(bob.dm.message(&p2.message.id).await.unwrap().unwrap().deleted);
    }

    #[test]
    fn a_strangers_markdown_request_has_nothing_to_click() {
        let md = |t: &str| DmService::kind_of_text(t, TextFormat::Markdown).is_request_text();
        assert!(md("**hi**, it is me"));
        assert!(!md("[hi](https:&#47;&#47;evil.example)"), "an entity spells the address of a mark");
        assert!(!md("https:&#47;&#47;evil.example"), "an entity spells a bare address");
        assert!(!md("[hi](https://evil.example)"));
    }

    #[tokio::test]
    async fn markdown_travels_with_its_format_and_an_edit_can_change_it() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        let md = alice.dm.prepare_text_as(&alice.keys, &bob.pk(), "**Plan**\n\n- one\n- `two`", TextFormat::Markdown, Some(&p.message.id)).await.unwrap();
        assert_eq!(md.message.fmt.as_deref(), Some("md"));
        assert!(md.message.rich.is_some());
        bob.receive(&peer_event(&md)).await;

        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let m = bob.dm.message(&md.message.id).await.unwrap().unwrap();
        assert_eq!(m.text.as_deref(), Some("**Plan**\n\n- one\n- `two`"), "the text is what the author typed");
        assert_eq!(m.fmt.as_deref(), Some("md"));
        let Some([MdBlock::Para { .. }, MdBlock::List { items, .. }]) = m.rich.as_deref() else { panic!("{:?}", m.rich) };
        assert_eq!(items.len(), 2);
        assert_eq!(chat.last_preview.as_deref(), Some("Plan\none\ntwo"), "the list of chats shows the words");

        // A quote of it shows the words too.
        let r = bob.dm.prepare_text(&bob.keys, &alice.pk(), "ok", Some(&md.message.id)).await.unwrap();
        assert_eq!(r.message.reply_to.unwrap().text.as_deref(), Some("Plan one two"));

        // Edited into plain text: the stars stay stars.
        let e = alice.dm.prepare_edit(&alice.keys, &md.message.id, "**not bold**").await.unwrap();
        assert_eq!((e.message.fmt.as_deref(), e.message.rich.is_none()), (None, true));
        bob.receive(&peer_event(&e)).await;
        let m = bob.dm.message(&md.message.id).await.unwrap().unwrap();
        assert_eq!((m.text.as_deref(), m.fmt.as_deref(), m.rich.is_none()), (Some("**not bold**"), None, true));

        // And back into Markdown.
        let e = alice.dm.prepare_edit_as(&alice.keys, &md.message.id, "*again*", TextFormat::Markdown).await.unwrap();
        bob.receive(&peer_event(&e)).await;
        let m = bob.dm.message(&md.message.id).await.unwrap().unwrap();
        assert_eq!(m.fmt.as_deref(), Some("md"));
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().last_preview.as_deref(), Some("ok"));
        assert_eq!(
            messenger_store::messages::get(bob.dm.store(), &md.message.id).await.unwrap().unwrap().plain.as_deref(),
            Some("again")
        );
    }

    #[tokio::test]
    async fn edit_that_overtakes_its_target_is_applied_on_arrival() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "v1", None).await.unwrap();
        let e = alice.dm.prepare_edit(&alice.keys, &p.message.id, "v2").await.unwrap();
        assert!(bob.receive(&peer_event(&e)).await.is_empty(), "target unknown yet");
        bob.receive(&peer_event(&p)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let msgs = bob.dm.messages(&chat.id, None, 50).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].text.as_deref(), Some("v2"));
    }

    /// The self-copy lands on my relays; the peer's copy goes elsewhere. A
    /// message whose peer copy the outbox tracks follows the outbox, not
    /// the echo: the echo would show it sent when nothing reached the peer.
    #[tokio::test]
    async fn the_echo_of_my_copy_does_not_speak_for_the_peers_copy() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        alice.dm.attach_outbox(&p.tracking_id, "outbox-1").await.unwrap();
        assert!(alice.receive(&self_event(&p)).await.is_empty());
        let m = alice.dm.message(&p.message.id).await.unwrap().unwrap();
        assert_eq!(m.status, "queued", "still waiting for the peer's copy");
        assert!(p.expiring, "a new message has a deadline");
        let e = alice.dm.prepare_edit(&alice.keys, &p.message.id, "hello").await.unwrap();
        assert!(!e.expiring, "an edit is tried until it leaves");
    }

    #[tokio::test]
    async fn second_device_and_relogin_rebuild_history_from_copies() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let a1 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "one", None).await.unwrap();
        bob.receive(&peer_event(&a1)).await;
        bob.clock.0.store(1_000_020, Ordering::SeqCst);
        let b1 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "two", None).await.unwrap();
        alice.receive(&peer_event(&b1)).await;

        // Our own self-copy coming back marks the message as sent.
        assert_eq!(names(&alice.receive(&self_event(&a1)).await), vec!["dm.updated"]);
        assert_eq!(alice.dm.message(&a1.message.id).await.unwrap().unwrap().status, "sent");
        assert!(alice.receive(&self_event(&a1)).await.is_empty(), "idempotent");

        // Alice's second device (same key, empty store) started later and
        // gets everything through history sync.
        let mut device2 = Party::with_keys(alice.keys.clone()).await;
        device2.session_started_at = 2_000_000;
        let fx = device2.receive_from(&self_event(&a1), true).await;
        assert_eq!(names(&fx), vec!["dm.message"], "history never notifies");
        device2.receive_from(&peer_event(&b1), true).await;
        let chat = device2.dm.open_chat(&bob.pk()).await.unwrap();
        assert_eq!(chat.unread, 0, "history does not count as unread");
        let msgs = device2.dm.messages(&chat.id, None, 50).await.unwrap();
        assert_eq!(msgs.iter().map(|m| (m.direction.as_str(), m.text.as_deref().unwrap())).collect::<Vec<_>>(), vec![("out", "one"), ("in", "two")]);
        assert_eq!(msgs[0].status, "sent");
        assert_eq!(msgs[0].id, a1.message.id);
    }

    /// A note of mine as my other device gets it.
    fn own_note(keys: &Keys, note: &Envelope, at: i64) -> WireEvent {
        crate::wrap::wrap_own(keys, &note.encode(), at).unwrap()
    }

    #[tokio::test]
    async fn what_one_device_reads_or_hides_the_other_does_too() {
        let alice = Party::new().await;
        let phone = Party::with_keys(alice.keys.clone()).await;
        let bob = Party::new().await;
        let b1 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "one", None).await.unwrap();
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let b2 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "two", None).await.unwrap();
        for p in [&b1, &b2] {
            alice.receive(&peer_event(p)).await;
            phone.receive(&peer_event(p)).await;
        }
        let chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        assert_eq!((chat.unread, phone.dm.open_chat(&bob.pk()).await.unwrap().unread), (2, 2));

        // Read on the computer: the phone is told, once.
        let read = alice.dm.mark_read(&chat.id).await.unwrap().expect("a note for the phone");
        assert_eq!(read, Envelope::own_read(&chat.id, b2.message.created_at));
        assert!(alice.dm.mark_read(&chat.id).await.unwrap().is_none(), "nothing new to tell");
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &read, 1_000_020)).await), vec!["chat.read"]);
        assert_eq!(phone.dm.open_chat(&bob.pk()).await.unwrap().unread, 0);

        // Removed for me on the computer: gone on the phone, and the list
        // shows what is left.
        let hide = alice.dm.delete_local(&b2.message.id).await.unwrap();
        assert_eq!(alice.dm.open_chat(&bob.pk()).await.unwrap().last_preview.as_deref(), Some("one"));
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &hide, 1_000_021)).await), vec!["dm.updated"]);
        assert!(phone.dm.message(&b2.message.id).await.unwrap().unwrap().deleted);
        let on_phone = phone.dm.open_chat(&bob.pk()).await.unwrap();
        assert_eq!(on_phone.last_preview.as_deref(), Some("one"));
        assert_eq!(phone.dm.list_chats(true).await.unwrap().len(), 1, "a note makes no chat with myself");
    }

    #[tokio::test]
    async fn notes_hold_for_what_comes_after_them() {
        let alice = Party::new().await;
        let phone = Party::with_keys(alice.keys.clone()).await;
        let bob = Party::new().await;
        let b1 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "one", None).await.unwrap();
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let b2 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "two", None).await.unwrap();
        bob.clock.0.store(1_000_020, Ordering::SeqCst);
        let b3 = bob.dm.prepare_text(&bob.keys, &alice.pk(), "three", None).await.unwrap();
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);

        // The phone was away: the notes come before the messages they name.
        let read = Envelope::own_read(&chat_id, b2.message.created_at);
        let hide = Envelope::own_hide(&chat_id, &b1.message.id);
        assert!(phone.receive(&own_note(&alice.keys, &read, 1_000_030)).await.is_empty());
        assert!(phone.receive(&own_note(&alice.keys, &hide, 1_000_031)).await.is_empty());
        assert!(phone.dm.list_chats(true).await.unwrap().is_empty(), "no chat before its messages");
        for p in [&b3, &b1, &b2] {
            phone.receive(&peer_event(p)).await;
        }
        let chat = phone.dm.open_chat(&bob.pk()).await.unwrap();
        assert_eq!(chat.unread, 1, "only what came after the read");
        assert!(phone.dm.message(&b1.message.id).await.unwrap().unwrap().deleted);
        assert_eq!(chat.last_preview.as_deref(), Some("three"));

        // An answer written on the computer: what came before is read.
        alice.clock.0.store(1_000_040, Ordering::SeqCst);
        alice.receive(&peer_event(&b3)).await;
        let answer = alice.dm.prepare_text(&alice.keys, &bob.pk(), "ok", None).await.unwrap();
        assert_eq!(names(&phone.receive(&self_event(&answer)).await), vec!["chat.read", "dm.message"]);
        assert_eq!(phone.dm.open_chat(&bob.pk()).await.unwrap().unread, 0);
    }

    #[tokio::test]
    async fn plain_text_from_other_clients_unknown_types_and_mute() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        bob.contacts.add(&bob.pk(), alice.pk().as_hex(), Some("Al")).await.unwrap();

        let bare = wrap(&alice.keys, bob.pk(), "just text, no envelope", 1_000_001, None).unwrap();
        assert_eq!(names(&bob.receive(&bare.to_peer).await), vec!["dm.message", "notify"]);
        let sticker = wrap(&alice.keys, bob.pk(), r#"{"v":1,"t":"sticker","pack":"p","text":"alt"}"#, 1_000_002, None).unwrap();
        bob.receive(&sticker.to_peer).await;
        let control = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_accept").encode(), 1_000_003, None).unwrap();
        assert!(bob.receive(&control.to_peer).await.is_empty(), "control rows are hidden");

        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        assert_eq!(chat.title, "Al");
        assert!(chat.is_contact);
        let msgs = bob.dm.messages(&chat.id, None, 50).await.unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].text.as_deref(), Some("just text, no envelope"));
        assert_eq!(msgs[1].content_type, "unknown", "a type this side does not know, its name in the envelope");

        bob.dm.set_muted(&chat.id, true).await.unwrap();
        assert!(bob.dm.chat(&chat.id).await.unwrap().unwrap().is_muted);
        let quiet = wrap(&alice.keys, bob.pk(), &Envelope::text("psst").encode(), 1_000_004, None).unwrap();
        assert_eq!(names(&bob.receive(&quiet.to_peer).await), vec!["dm.message"], "muted chats do not notify");
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 3);
    }

    #[tokio::test]
    async fn pagination_notes_to_self_and_chat_flags() {
        let me = Party::new().await;
        let memo = me.dm.prepare_text(&me.keys, &me.pk(), "note", None).await.unwrap();
        assert!(memo.to_self.is_none());
        assert!(me.receive(&peer_event(&memo)).await.len() <= 1);
        let chat = me.dm.open_chat(&me.pk()).await.unwrap();
        assert_eq!(me.dm.messages(&chat.id, None, 50).await.unwrap().len(), 1);
        assert_eq!(chat.unread, 0);

        let bob = Party::new().await;
        for i in 0..25 {
            me.dm.prepare_text(&me.keys, &bob.pk(), &format!("m{i}"), None).await.unwrap();
        }
        let c = me.dm.open_chat(&bob.pk()).await.unwrap();
        let page1 = me.dm.messages(&c.id, None, 10).await.unwrap();
        assert_eq!(page1.first().unwrap().text.as_deref(), Some("m15"));
        let page2 = me.dm.messages(&c.id, Some(page1[0].created_at), 10).await.unwrap();
        assert_eq!(page2.first().unwrap().text.as_deref(), Some("m5"));
        assert_eq!(page2.last().unwrap().text.as_deref(), Some("m14"));

        me.dm.set_pinned(&c.id, true).await.unwrap();
        assert_eq!(me.dm.list_chats(false).await.unwrap()[0].id, c.id);
        me.dm.set_archived(&c.id, true).await.unwrap();
        assert_eq!(me.dm.list_chats(false).await.unwrap().len(), 1);
        me.dm.delete_chat(&c.id).await.unwrap();
        assert!(me.dm.chat(&c.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn routes_become_hints() {
        use crate::handler::DmRoutesHandler;
        use messenger_core::{Handler, MetaInbound};
        let alice = Party::new().await;
        let bob = Party::new().await;
        let h = DmRoutesHandler::new(alice.dm.store().clone());
        h.handle(
            MetaInbound::DmRelays {
                author: bob.pk(),
                created_at: Timestamp(5),
                relays: vec!["wss://inbox.example/".into(), "not a url".into(), "wss://inbox.example".into()],
                via: None,
            },
            &alice.ctx(),
        )
        .await
        .unwrap();
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "x", None).await.unwrap();
        match p.to_peer {
            Outbound::PublishToInbox { hint_relays, recipient, .. } => {
                assert_eq!(recipient, bob.pk());
                assert_eq!(hint_relays.iter().map(|u| u.as_str()).collect::<Vec<_>>(), vec!["wss://inbox.example"]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn messages_missed_while_offline_are_unread_but_silent() {
        let alice = Party::new().await;
        let mut bob = Party::new().await;
        // Bob was last online at 999_500; Alice wrote at 999_800; Bob's new
        // session starts at 1_000_000 and fetches it as history.
        bob.dm.set_unread_floor(999_500);
        bob.session_started_at = 1_000_000;
        let missed = wrap(&alice.keys, bob.pk(), &Envelope::text("while you were away").encode(), 999_800, None).unwrap();
        let old = wrap(&alice.keys, bob.pk(), &Envelope::text("ancient").encode(), 900_000, None).unwrap();
        assert_eq!(names(&bob.receive_from(&missed.to_peer, true).await), vec!["dm.message"], "no notification");
        bob.receive_from(&old.to_peer, true).await;
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 1, "only the missed one");
    }

    /// A message whose wrap waited for the post-quantum secret of the
    /// account and opens only now was never shown: it is not read yet,
    /// however old its date and whatever the floor, and rings nothing; the
    /// round that opened it hears how many landed. My own copy, and the
    /// same message without the wait, count as before.
    #[tokio::test]
    async fn a_message_whose_wrap_waited_lands_as_not_read_and_silent() {
        use messenger_core::inbound::as_waited;
        use std::sync::atomic::AtomicU64;
        let alice = Party::new().await;
        let mut bob = Party::new().await;
        bob.session_started_at = 1_000_000;
        let landed = Arc::new(AtomicU64::new(0));
        // No floor at all (a database restored), then one after the message.
        let first = wrap(&alice.keys, bob.pk(), &Envelope::text("sealed long ago").encode(), 900_000, None).unwrap();
        let fx = as_waited(landed.clone(), bob.receive_from(&first.to_peer, true)).await;
        assert_eq!(names(&fx), vec!["dm.message"], "no notification");
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 1);
        bob.dm.set_unread_floor(999_500);
        let second = wrap(&alice.keys, bob.pk(), &Envelope::text("and before the floor").encode(), 900_100, None).unwrap();
        as_waited(landed.clone(), bob.receive_from(&second.to_peer, true)).await;
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 2);
        assert_eq!(landed.load(Ordering::SeqCst), 2);
        // The same wrap again is a copy: nothing more.
        as_waited(landed.clone(), bob.receive_from(&second.to_peer, true)).await;
        assert_eq!((bob.dm.open_chat(&alice.pk()).await.unwrap().unread, landed.load(Ordering::SeqCst)), (2, 2));
        // What I wrote on another device is read by who wrote it.
        let mine = wrap(&bob.keys, alice.pk(), &Envelope::text("my own, late").encode(), 900_200, None).unwrap();
        as_waited(landed.clone(), bob.receive_from(mine.to_self.as_ref().unwrap(), true)).await;
        assert_eq!(landed.load(Ordering::SeqCst), 2);
        // History that did not wait counts by the floor, as ever.
        let old = wrap(&alice.keys, bob.pk(), &Envelope::text("plain history").encode(), 900_300, None).unwrap();
        bob.receive_from(&old.to_peer, true).await;
        assert_eq!(bob.dm.open_chat(&alice.pk()).await.unwrap().unread, 0, "my own message read the chat, and old history adds nothing");
        assert!(!messenger_core::inbound::waited());
    }

    // ─── Stage 5b: the relationship matrix in motion ────────────────────────

    use crate::relationship::Action;
    use crate::requests::{DmSettings, RequestView, UI_EVENT_DM_REQUEST, MAX_REQUESTS};
    use messenger_store::dm_relations;

    async fn gated() -> Party {
        gated_with(Keys::generate()).await
    }

    /// A device as the app runs it: the relationship gate on.
    async fn gated_with(keys: Keys) -> Party {
        let p = Party::with_keys(keys).await;
        p.dm.set_gate(true);
        p.dm.set_signer(Some(p.keys.clone()));
        p
    }

    /// Wraps of a list of outbounds that the peer can open.
    fn for_peer(outs: &[Outbound]) -> Vec<WireEvent> {
        outs.iter()
            .filter_map(|o| match o {
                Outbound::PublishToInbox { event, .. } => Some(event.clone()),
                _ => None,
            })
            .collect()
    }

    fn sends(effects: &[Effect]) -> Vec<Outbound> {
        effects.iter().filter_map(|e| if let Effect::Send(o) = e { Some(o.clone()) } else { None }).collect()
    }

    async fn mode(p: &Party, peer: &Party) -> String {
        p.dm.relation(&peer.pk()).await.unwrap().mode
    }

    async fn visible(p: &Party, peer: &Party) -> Vec<String> {
        let chat = p.dm.open_chat(&peer.pk()).await.unwrap();
        p.dm.messages(&chat.id, None, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|m| if m.content_type == "system" { format!("[{}]", m.text.unwrap()) } else { m.text.unwrap_or_default() })
            .collect()
    }

    fn reason(e: MessengerError) -> String {
        match e {
            MessengerError::Invalid(s) => s,
            other => other.to_string(),
        }
    }

    /// A directory that holds the first question for a key of anybody but
    /// me until it is let go (`go`), and says when it holds one
    /// (`entered`): an action of mine stopped at the seal of its signal,
    /// between its read of the relation and its write.
    struct Stalling {
        kept: crate::pq::Kept,
        armed: std::sync::atomic::AtomicBool,
        entered: tokio::sync::Notify,
        go: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl crate::pq::PqDirectory for Stalling {
        async fn key_of(&self, me: &PubKey, whom: &PubKey, server: Option<&str>, ask: crate::pq::Ask) -> Result<Option<messenger_giftwrap::KemPublicKey>> {
            if whom != me && self.armed.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.go.notified().await;
            }
            crate::pq::PqDirectory::key_of(&self.kept, me, whom, server, ask).await
        }
    }

    /// The peer's accept that lands while an action of mine is between its
    /// read of the relation and its write is not lost: the writers of a
    /// relation take turns (`DmService::in_turn`), so the accept is
    /// applied after the action and the chat is open on my side, as it is
    /// on the peer's. Before, the action wrote back the relation it had
    /// read, without the accept, and my side stayed «request sent» for
    /// good (private::tests::a_link_with_the_card_of_its_server_leads_there
    /// of the runtime, red about once in ten runs).
    #[tokio::test]
    async fn an_accept_that_lands_during_an_action_of_mine_is_kept() {
        use std::sync::atomic::AtomicBool;
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hello, may I?", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        for w in for_peer(&p.followups) {
            bob.receive(&w).await;
        }
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        let accept = for_peer(&acc.outbounds);
        assert_eq!(accept.len(), 1);
        assert_eq!(mode(&alice, &bob).await, "request_sent");

        let stall = Arc::new(Stalling {
            kept: crate::pq::Kept(alice.dm.store().clone()),
            armed: AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            go: tokio::sync::Notify::new(),
        });
        alice.dm.set_pq(stall.clone());
        let landed = AtomicBool::new(false);
        // My action (a request told at once, as opening the chat of a card
        // sends it): held at the seal of its accept.
        let bob_pk = bob.pk();
        let act = alice.dm.request_told(&alice.keys, &bob_pk);
        let arrive = async {
            stall.entered.notified().await;
            let receive = async {
                let fx = alice.receive(&accept[0]).await;
                landed.store(true, Ordering::SeqCst);
                fx
            };
            // The action goes on once the accept has landed, or once the
            // accept can only wait for the turn the action holds.
            let release = async {
                while !(landed.load(Ordering::SeqCst) || alice.dm.relations_turn.try_lock().is_err()) {
                    tokio::task::yield_now().await;
                }
                stall.go.notify_one();
            };
            tokio::join!(receive, release).0
        };
        let (acted, _) = tokio::join!(act, arrive);
        acted.unwrap();
        assert_eq!(mode(&alice, &bob).await, "full_chat", "the accept of the peer stands");
        assert_eq!(mode(&bob, &alice).await, "full_chat");
    }

    /// Alice and Bob in a mutual chat.
    async fn mutual() -> (Party, Party) {
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        for w in for_peer(&p.followups) {
            bob.receive(&w).await;
        }
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        for w in for_peer(&acc.outbounds) {
            for back in for_peer(&sends(&alice.receive(&w).await)) {
                bob.receive(&back).await;
            }
        }
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        assert_eq!(mode(&bob, &alice).await, "full_chat");
        (alice, bob)
    }

    #[tokio::test]
    async fn request_accept_and_confirm_back() {
        let alice = gated().await;
        let bob = gated().await;
        assert_eq!(mode(&alice, &bob).await, "first_contact");

        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hello, may I?", None).await.unwrap();
        assert!(p.became_contact);
        let accepts = for_peer(&p.followups);
        assert_eq!(accepts.len(), 1, "the request carries one accept");
        assert_eq!(mode(&alice, &bob).await, "request_sent");
        assert_eq!(visible(&alice, &bob).await, vec!["hello, may I?", "[request_sent]"]);
        let chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        assert!(!chat.can_send, "one message until approval");
        assert_eq!(chat.last_preview.as_deref(), Some("hello, may I?"), "system lines are not previews");
        let err = alice.dm.prepare_text(&alice.keys, &bob.pk(), "and another", None).await.unwrap_err();
        assert_eq!(reason(err), "dm_waiting_approval");

        // Bob: the text, then the accept. A request is told by its queue,
        // never by a notification.
        let fx = bob.receive(&peer_event(&p)).await;
        assert!(!names(&fx).contains(&"notify".to_string()), "{:?}", names(&fx));
        assert_eq!(request_events(&fx), vec![serde_json::json!({ "peer": alice.pk().as_hex(), "pending": 1 })]);
        assert_eq!(bob.dm.requests_count().await.unwrap(), 1);
        assert_eq!(bob.dm.total_unread().await.unwrap(), 0, "a request is not counted as waiting");
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert!(bob.receive(&accepts[0]).await.iter().all(|e| !matches!(e, Effect::Send(_))), "a stranger's accept is not confirmed");
        assert_eq!(visible(&bob, &alice).await, vec!["[request_received]", "hello, may I?"], "one system line only");
        assert_eq!(reason(bob.dm.prepare_text(&bob.keys, &alice.pk(), "hi", None).await.unwrap_err()), "dm_answer_request_first");

        // A pushy sender forging a second message gets nowhere.
        let spam = wrap(&alice.keys, bob.pk(), &Envelope::text("answer me!").encode(), 1_000_050, None).unwrap();
        assert!(bob.receive(&spam.to_peer).await.is_empty());
        assert_eq!(visible(&bob, &alice).await.len(), 2);

        // Bob accepts: the queue is counted again, and what waited counts.
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        assert_eq!(acc.relation.mode, "full_chat");
        assert!(acc.relation.can_send);
        assert!(acc.events.iter().any(|e| e.name == UI_EVENT_DM_REQUEST && e.payload["pending"] == 0), "{:?}", acc.events);
        assert_eq!(bob.dm.total_unread().await.unwrap(), 1);
        let bob_accept = for_peer(&acc.outbounds);
        assert_eq!(bob_accept.len(), 1);

        // Alice learns it, shows it once, and confirms back.
        let fx = alice.receive(&bob_accept[0]).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        let back = for_peer(&sends(&fx));
        assert_eq!(back.len(), 1, "confirm-back");
        assert!(visible(&alice, &bob).await.contains(&"[request_accepted]".to_string()));

        // Bob gets the confirm-back: no echo, no second line.
        let fx = bob.receive(&back[0]).await;
        assert!(sends(&fx).is_empty(), "no ping-pong");
        assert_eq!(visible(&bob, &alice).await.iter().filter(|l| *l == "[request_accepted]").count(), 1);

        // Now both talk freely.
        let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "sure", None).await.unwrap();
        assert!(m.followups.is_empty() && !m.became_contact);
        alice.receive(&peer_event(&m)).await;
        alice.dm.prepare_text(&alice.keys, &bob.pk(), "great", None).await.unwrap();
    }

    /// The events `dm.request` among the effects, by their payload.
    fn request_events(effects: &[Effect]) -> Vec<serde_json::Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Emit(u) if u.name == UI_EVENT_DM_REQUEST => Some(u.payload.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many times `line` is in what `p` shows of the chat with `peer`.
    async fn lines(p: &Party, peer: &Party, line: &str) -> usize {
        visible(p, peer).await.iter().filter(|l| *l == line).count()
    }

    /// Bob added Alice quietly; then she asks, the text first and her
    /// accept after it. The text makes them mutual on his side, so her
    /// accept changes nothing there: his accept still goes back (once),
    /// she leaves "request sent", and nobody sees a line twice.
    #[tokio::test]
    async fn a_silently_added_contacts_request_gets_a_confirm_back() {
        let alice = gated().await;
        let bob = gated().await;
        assert!(bob.dm.act(&bob.keys, &alice.pk(), Action::Request).await.unwrap().outbounds.is_empty(), "a quiet add");

        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi, it is Alice", None).await.unwrap();
        let fx = bob.receive(&peer_event(&p)).await;
        let back = for_peer(&sends(&fx));
        assert_eq!(back.len(), 1, "her text owed my accept: {:?}", names(&fx));
        assert_eq!(mode(&bob, &alice).await, "full_chat");
        assert!(sends(&bob.receive(&for_peer(&p.followups)[0]).await).is_empty(), "her accept owes nothing more");

        // Alice hears it: the chat is open, she may write on.
        let fx = alice.receive(&back[0]).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        alice.dm.prepare_text(&alice.keys, &bob.pk(), "great", None).await.unwrap();
        // Her confirm-back ends there.
        for w in for_peer(&sends(&fx)) {
            assert!(sends(&bob.receive(&w).await).is_empty(), "no ping-pong");
        }
        assert!(sends(&bob.dm.sweep_requests(1_000_100).await.unwrap()).is_empty(), "nothing is left owed");
        assert_eq!(lines(&bob, &alice, "[request_accepted]").await, 1);
        assert_eq!(lines(&alice, &bob, "[request_accepted]").await, 1);
    }

    /// An accept heard while the session is locked cannot be answered
    /// then: the answer waits on disk and goes when the keys are back,
    /// with the sweep, once.
    #[tokio::test]
    async fn an_accept_heard_without_a_signer_is_confirmed_when_the_signer_returns() {
        let alice = gated().await;
        let bob = gated().await;
        bob.dm.act(&bob.keys, &alice.pk(), Action::Request).await.unwrap();
        bob.dm.set_signer(None);
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi, it is Alice", None).await.unwrap();
        assert!(sends(&bob.receive(&peer_event(&p)).await).is_empty());
        assert!(sends(&bob.receive(&for_peer(&p.followups)[0]).await).is_empty());
        assert!(sends(&bob.dm.sweep_requests(1_000_100).await.unwrap()).is_empty(), "still locked");
        assert_eq!(mode(&bob, &alice).await, "full_chat");

        bob.dm.set_signer(Some(bob.keys.clone()));
        let back = for_peer(&sends(&bob.dm.sweep_requests(1_000_200).await.unwrap()));
        assert_eq!(back.len(), 1, "paid when the keys are back");
        assert!(sends(&bob.dm.sweep_requests(1_000_300).await.unwrap()).is_empty(), "once");
        alice.receive(&back[0]).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        alice.dm.prepare_text(&alice.keys, &bob.pk(), "great", None).await.unwrap();

        // The same with an invitation: admitted while locked, answered later.
        let carol = gated().await;
        let dave = gated().await;
        invite_of(&dave, "123456", None, None).await;
        dave.dm.set_signer(None);
        let ask = carol.dm.request_by_invite(&carol.keys, &dave.pk(), "123456").await.unwrap();
        assert!(sends(&dave.receive(&for_peer(&ask.outbounds)[0]).await).is_empty());
        assert_eq!(mode(&dave, &carol).await, "full_chat", "let in by the invitation");
        dave.dm.set_signer(Some(dave.keys.clone()));
        let back = for_peer(&sends(&dave.dm.sweep_requests(1_000_100).await.unwrap()));
        assert_eq!(back.len(), 1);
        carol.receive(&back[0]).await;
        assert_eq!(mode(&carol, &dave).await, "full_chat");
    }

    /// An accept that came as history (by a sync, or dated before the
    /// session) is not answered as it comes, but once the history caught
    /// up (the sweep), unless the history brought my newer answer too.
    #[tokio::test]
    async fn an_accept_that_came_as_history_is_still_confirmed() {
        let carol = gated().await;
        let mut dave = gated().await;
        dave.session_started_at = 2_000_000;
        dave.dm.act(&dave.keys, &carol.pk(), Action::Request).await.unwrap();
        let p = carol.dm.prepare_text(&carol.keys, &dave.pk(), "hi, it is Carol", None).await.unwrap();
        assert!(sends(&dave.receive_from(&peer_event(&p), true).await).is_empty());
        assert!(sends(&dave.receive_from(&for_peer(&p.followups)[0], true).await).is_empty(), "not as it comes");
        let decided = dave.dm.load_relation(&carol.pk()).await.unwrap().decided_at;
        let owed = |p: &Party| {
            let dm = p.dm.clone();
            async move { dm.relations_owed().await.unwrap() }
        };
        dave.dm.relations_settled().await.unwrap();
        // The accept goes a while after the decision: it is dated as its
        // copy dates it on my other devices, and the list tells the date.
        dave.clock.0.store(1_000_050, Ordering::SeqCst);
        let paid = sends(&dave.dm.sweep_requests(1_000_100).await.unwrap());
        let back = for_peer(&paid);
        assert_eq!(back.len(), 1, "after the history");
        let here = dave.dm.load_relation(&carol.pk()).await.unwrap().decided_at;
        assert!(here > decided, "{here} > {decided}");
        let phone = gated_with(dave.keys.clone()).await;
        phone.dm.act(&phone.keys, &carol.pk(), Action::Request).await.unwrap();
        phone.receive_from(&own_copy(&paid), true).await;
        assert_eq!(phone.dm.load_relation(&carol.pk()).await.unwrap().decided_at, here, "one date on both devices");
        assert!(owed(&dave).await, "the new date is owed to the list");
        carol.receive(&back[0]).await;
        assert_eq!(mode(&carol, &dave).await, "full_chat");

        // A device of mine that answered already: its copy, in the same
        // history, says so, and nothing is sent twice.
        let erin = gated().await;
        let frank = gated().await;
        frank.dm.act(&frank.keys, &erin.pk(), Action::Request).await.unwrap();
        let accept = wrap(&erin.keys, frank.pk(), &Envelope::control("dm_accept").encode(), 1_000_001, None).unwrap();
        let answer = frank.receive(&accept.to_peer).await;
        assert_eq!(for_peer(&sends(&answer)).len(), 1, "answered live");
        let mut desk = gated_with(frank.keys.clone()).await;
        desk.session_started_at = 2_000_000;
        desk.receive_from(&own_copy(&sends(&answer)), true).await;
        assert!(sends(&desk.receive_from(&accept.to_peer, true).await).is_empty());
        assert_eq!(mode(&desk, &erin).await, "full_chat");
        assert!(sends(&desk.dm.sweep_requests(1_000_100).await.unwrap()).is_empty(), "my other device answered");
    }

    /// A row stored and then the process killed before it landed: no chat,
    /// nothing unread. The next copy of it lands it, once.
    #[tokio::test]
    async fn a_copy_of_a_message_whose_landing_was_cut_lands_it() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "are you there?", None).await.unwrap();
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        // What `apply_inbound` writes first, alone.
        let event = peer_event(&p);
        let inserted = repo::insert(
            bob.dm.store(),
            &NewMessage {
                id: p.message.id.clone(),
                chat_id: chat_id.clone(),
                wire_id: Some(event.id.as_hex().to_string()),
                direction: repo::DIR_IN.into(),
                status: repo::STATUS_RECEIVED.into(),
                content_type: repo::CT_TEXT.into(),
                text: Some("are you there?".into()),
                envelope_json: Envelope::text("are you there?").encode(),
                sender_pubkey: alice.pk().as_hex().to_string(),
                reply_to_id: None,
                target_id: None,
                created_at: p.message.created_at,
                is_hidden: false,
                outbox_local_id: None,
                media_json: None,
            },
        )
        .await
        .unwrap();
        assert!(inserted);
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none(), "cut before the landing");

        let fx = bob.receive(&event).await;
        assert!(names(&fx).contains(&UI_EVENT_DM_MESSAGE.to_string()), "{:?}", names(&fx));
        let chat = bob.dm.chat(&chat_id).await.unwrap().expect("the chat is there now");
        assert_eq!((chat.last_message_at, chat.unread), (Some(p.message.created_at), 1));
        assert_eq!(chat.last_preview.as_deref(), Some("are you there?"));
        assert!(bob.receive(&event).await.is_empty(), "the next copy is a copy");
        assert_eq!(bob.dm.chat(&chat_id).await.unwrap().unwrap().unread, 1, "counted once");
    }

    #[tokio::test]
    async fn accept_overtaking_the_request_text_does_not_lose_it() {
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "the request", None).await.unwrap();
        // A stranger's signal before any word of theirs is not heard and
        // leaves nothing behind, not even its hidden row: their will is
        // implied by the text.
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        assert!(bob.receive(&for_peer(&p.followups)[0]).await.is_empty());
        assert_eq!(mode(&bob, &alice).await, "first_contact");
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none(), "no chat");
        assert!(dm_relations::get(bob.dm.store(), alice.pk().as_hex(), None).await.unwrap().is_none(), "no row");
        assert_eq!(repo::count_in_chat(bob.dm.store(), &chat_id).await.unwrap(), 0, "no message row either");
        bob.receive(&peer_event(&p)).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert!(visible(&bob, &alice).await.contains(&"the request".to_string()));
    }

    #[tokio::test]
    async fn a_block_holds_whatever_the_date_of_the_message() {
        // My block. A fresh database in its first session (no unread floor)
        // is where restored history is taken as it was: still dropped.
        let (alice, bob) = mutual().await;
        bob.dm.act(&bob.keys, &alice.pk(), Action::Block).await.unwrap();
        let before = visible(&bob, &alice).await;
        for at in [1, 999_999, 1_000_100] {
            let fx = bare_text(&alice, &bob, "let me in", at).await;
            assert!(!names(&fx).contains(&"dm.message".to_string()), "at {at}: {fx:?}");
        }
        assert_eq!(visible(&bob, &alice).await, before);

        // The peer's block: what they "wrote before it" is no way past it.
        let (alice, bob) = mutual().await;
        let b = alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        for w in for_peer(&b.outbounds) {
            bob.receive(&w).await;
        }
        assert_eq!(mode(&bob, &alice).await, "blocked_by_peer");
        let fx = bare_text(&alice, &bob, "from the past", 1).await;
        assert!(!names(&fx).contains(&"dm.message".to_string()));
        assert!(!visible(&bob, &alice).await.contains(&"from the past".to_string()));
    }

    #[tokio::test]
    async fn a_backdated_stranger_still_gets_one_message() {
        let alice = gated().await;
        let bob = gated().await;
        // Bob had a session before: what comes is checked whatever its date.
        bob.dm.set_unread_floor(999_500);
        for at in 1..=20 {
            bare_text(&alice, &bob, &format!("spam {at}"), at).await;
        }
        let shown = visible(&bob, &alice).await;
        assert_eq!(shown.iter().filter(|s| s.starts_with("spam ")).count(), 1, "{shown:?}");
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert_eq!(held_count(&bob, &alice).await, crate::relations::HELD_PER_CHAT, "the rest held up to the limit, then dropped");
    }

    #[tokio::test]
    async fn a_message_newer_than_a_late_signal_keeps_the_request() {
        let alice = gated().await;
        let bob = gated().await;
        bob.dm.set_unread_floor(999_500);
        // Nothing heard of her yet (last signal 0): her text at 5000 is her
        // newest word, a removal dated 10 that comes after it is older.
        bare_text(&alice, &bob, "hello", 5_000).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert_eq!(bob.dm.load_relation(&alice.pk()).await.unwrap().last_signal_at, 5_000);
        let removed = wrap(&alice.keys, bob.pk(), &Envelope::control("contact_removed").encode(), 10, None).unwrap();
        bob.receive(&removed.to_peer).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert!(visible(&bob, &alice).await.contains(&"hello".to_string()));

        // Her text from the far future counts as written at my clock plus
        // the skew: her honest signals after that are heard.
        let alice = gated().await;
        let bob = gated().await;
        bare_text(&alice, &bob, "from 2100", YEAR_2100).await;
        assert_eq!(bob.dm.load_relation(&alice.pk()).await.unwrap().last_signal_at, 1_000_000 + crate::relationship::FLOOR_SKEW_SECS);
    }

    #[tokio::test]
    async fn a_far_future_message_does_not_move_my_clock() {
        let (alice, bob) = mutual().await;
        bare_text(&alice, &bob, "from 2036", 1_000_000 + 10 * 365 * 86_400).await;
        let mine = bob.dm.prepare_text(&bob.keys, &alice.pk(), "answer", None).await.unwrap();
        assert!(mine.message.created_at <= 1_000_000 + crate::relationship::FLOOR_SKEW_SECS + 1, "{}", mine.message.created_at);
        assert!(mine.message.created_at >= 1_000_000);
        // Several in one go still keep their order, within the skew.
        let next = bob.dm.prepare_text(&bob.keys, &alice.pk(), "and more", None).await.unwrap();
        assert!(next.message.created_at >= mine.message.created_at);
        assert!(next.message.created_at <= 1_000_000 + crate::relationship::FLOOR_SKEW_SECS + 1);
    }

    #[tokio::test]
    async fn an_unknown_type_is_kept_as_unknown() {
        let (alice, bob) = mutual().await;
        let name = format!("x\u{202E}{}", "y".repeat(2_000));
        let content = serde_json::json!({ "v": 1, "t": name, "text": "a text" }).to_string();
        let w = wrap(&alice.keys, bob.pk(), &content, 1_000_100, None).unwrap();
        assert!(names(&bob.receive(&w.to_peer).await).contains(&"dm.message".to_string()));
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let msgs = bob.dm.messages(&chat.id, None, 100).await.unwrap();
        let m = msgs.iter().find(|m| m.text.as_deref() == Some("a text")).expect("stored");
        assert_eq!(m.content_type, "unknown");
        let row = repo::get(bob.dm.store(), &m.id).await.unwrap().unwrap();
        assert_eq!(row.content_type, "unknown");
        assert_eq!(Envelope::parse(&row.envelope_json).unwrap().t, name, "the name stays in the envelope");
        // Known types are kept by their names.
        bare_text(&alice, &bob, "plain", 1_000_101).await;
        let msgs = bob.dm.messages(&chat.id, None, 100).await.unwrap();
        assert_eq!(msgs.iter().find(|m| m.text.as_deref() == Some("plain")).unwrap().content_type, "text");
    }

    #[tokio::test]
    async fn decline_then_a_new_request() {
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.receive(&for_peer(&p.followups)[0]).await;
        assert!(bob.dm.act(&alice.keys, &alice.pk(), Action::Accept).await.is_err(), "not with a foreign key on my own pubkey");

        let d = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
        assert_eq!(d.relation.mode, "request_declined_by_me");
        assert!(!d.relation.can_send, "no composer for the one who declined");
        assert!(!bob.dm.open_chat(&alice.pk()).await.unwrap().can_send);
        assert!(bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.is_err(), "nothing left to decline");
        assert!(visible(&bob, &alice).await.contains(&"hi".to_string()), "the request stays visible");

        alice.receive(&for_peer(&d.outbounds)[0]).await;
        assert_eq!(mode(&alice, &bob).await, "request_declined");
        assert_eq!(reason(alice.dm.prepare_text(&alice.keys, &bob.pk(), "please", None).await.unwrap_err()), "dm_request_declined");

        // A message from Bob must not undo his decline behind his back.
        assert_eq!(reason(bob.dm.prepare_text(&bob.keys, &alice.pk(), "changed my mind", None).await.unwrap_err()), "dm_declined_by_me");
        assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
        assert!(!visible(&bob, &alice).await.contains(&"changed my mind".to_string()));
        assert_eq!(mode(&alice, &bob).await, "request_declined", "no dm_accept leaked");

        // Bob changes his mind: adding Alice tells her at once.
        let again = bob.dm.act(&bob.keys, &alice.pk(), Action::Request).await.unwrap();
        assert_eq!(again.relation.mode, "request_sent");
        let fx = alice.receive(&for_peer(&again.outbounds)[0]).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat", "she still has him as a contact");
        for back in for_peer(&sends(&fx)) {
            bob.receive(&back).await;
        }
        assert_eq!(mode(&bob, &alice).await, "full_chat");
    }

    /// `from` writes `text` as a request; `to` gets the text and its accept
    /// in the given order (the outbox sends them at once, and offline sync
    /// brings wraps back in any order).
    async fn deliver_request(from: &Party, to: &Party, text: &str, accept_first: bool) {
        let p = from.dm.prepare_text(&from.keys, &to.pk(), text, None).await.unwrap();
        assert!(p.became_contact, "{text}: goes out as a request");
        let accepts = for_peer(&p.followups);
        assert_eq!(accepts.len(), 1);
        if accept_first {
            to.receive(&accepts[0]).await;
            to.receive(&peer_event(&p)).await;
        } else {
            to.receive(&peer_event(&p)).await;
            to.receive(&accepts[0]).await;
        }
    }

    /// A pair with a past: Alice's new request reaches Bob in either order,
    /// stays one message, and survives his accept.
    async fn new_request_lands(alice: &Party, bob: &Party, text: &str, accept_first: bool) {
        deliver_request(alice, bob, text, accept_first).await;
        new_request_stands(alice, bob, text, &format!("{text} (accept first: {accept_first})")).await;
    }

    /// The new request reached Bob: it is shown, stays one message (more is
    /// held, not shown), and survives his accept, which shows what was held.
    async fn new_request_stands(alice: &Party, bob: &Party, text: &str, case: &str) {
        assert_eq!(mode(bob, alice).await, "request_received", "{case}");
        assert!(visible(bob, alice).await.contains(&text.to_string()), "{case}: the request text is shown");
        let spam = wrap(&alice.keys, bob.pk(), &Envelope::text("and more").encode(), 2_000_000, None).unwrap();
        assert!(bob.receive(&spam.to_peer).await.is_empty(), "{case}: still one message per request");
        assert!(dm_held::is_held(bob.dm.store(), spam.rumor_id.as_hex()).await.unwrap(), "{case}: held");
        bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        assert_eq!(mode(bob, alice).await, "full_chat", "{case}");
        let shown = visible(bob, alice).await;
        assert!(shown.contains(&text.to_string()) && shown.contains(&"and more".to_string()), "{case}: {shown:?}");
        assert_eq!(held_count(bob, alice).await, 0, "{case}: my accept shows what was held");
        assert!(!repo::get(bob.dm.store(), spam.rumor_id.as_hex()).await.unwrap().unwrap().is_hidden, "{case}");
    }

    async fn held_count(p: &Party, peer: &Party) -> i64 {
        dm_held::count(p.dm.store(), &chats::dm_chat_id(peer.pk().as_hex(), None)).await.unwrap()
    }

    #[tokio::test]
    async fn a_new_request_after_both_removed_is_delivered() {
        for accept_first in [false, true] {
            let (alice, bob) = mutual().await;
            let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "old news", None).await.unwrap();
            bob.receive(&peer_event(&m)).await;
            let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            for w in for_peer(&r.outbounds) {
                bob.receive(&w).await;
            }
            let r = bob.dm.act(&bob.keys, &alice.pk(), Action::Remove).await.unwrap();
            for w in for_peer(&r.outbounds) {
                alice.receive(&w).await;
            }
            assert_eq!(mode(&alice, &bob).await, "both_removed");
            assert_eq!(mode(&bob, &alice).await, "both_removed");
            assert!(alice.dm.open_chat(&bob.pk()).await.unwrap().can_send, "the composer promises a new request");

            // Written before she left: still not delivered.
            let late = wrap(&alice.keys, bob.pk(), &Envelope::text("from before").encode(), m.message.created_at + 1, None).unwrap();
            assert!(bob.receive(&late.to_peer).await.is_empty());

            new_request_lands(&alice, &bob, "again", accept_first).await;
        }
    }

    #[tokio::test]
    async fn a_new_request_after_a_withdrawn_one_is_delivered() {
        for accept_first in [false, true] {
            let alice = gated().await;
            let bob = gated().await;
            deliver_request(&alice, &bob, "hi", false).await;
            let w = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            for s in for_peer(&w.outbounds) {
                bob.receive(&s).await;
            }
            // The withdrawal over her accept leaves his request answerable
            // (see pending_request_is_withdrawn_quietly_or_with_notice).
            assert_eq!(mode(&bob, &alice).await, "request_received");
            new_request_lands(&alice, &bob, "second try", accept_first).await;
            assert!(visible(&bob, &alice).await.contains(&"hi".to_string()), "the old request stays");
        }
    }

    #[tokio::test]
    async fn a_new_request_after_decline_and_removal_is_delivered() {
        for accept_first in [false, true] {
            let alice = gated().await;
            let bob = gated().await;
            deliver_request(&alice, &bob, "hi", false).await;
            let d = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
            for s in for_peer(&d.outbounds) {
                alice.receive(&s).await;
            }
            assert_eq!(mode(&alice, &bob).await, "request_declined");
            let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            for s in for_peer(&r.outbounds) {
                bob.receive(&s).await;
            }
            assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
            new_request_lands(&alice, &bob, "please reconsider", accept_first).await;
        }
    }

    /// A raw text of `from` to `to` (no `dm_accept`, as a plain NIP-17 or a
    /// modified client sends it) at the rumor time `at`.
    async fn bare_text(from: &Party, to: &Party, text: &str, at: i64) -> Vec<Effect> {
        let w = wrap(&from.keys, to.pk(), &Envelope::text(text).encode(), at, None).unwrap();
        to.receive(&w.to_peer).await
    }

    fn count(shown: &[String], texts: &[&str]) -> usize {
        shown.iter().filter(|s| texts.contains(&s.as_str())).count()
    }

    const YEAR_2100: i64 = 4_102_444_800;

    /// The clock of the store (`msg_chats.updated_at`): the machine's, not
    /// the party's.
    fn wall_now() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }

    #[tokio::test]
    async fn a_far_future_signal_opens_at_most_one_more_message() {
        let alice = gated().await;
        let bob = gated().await;
        bare_text(&alice, &bob, "hello", 1_000_001).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        // A withdrawal dated 2100 over her own (implied) approval: a no-op
        // that must not lift the limit for good.
        let cancel = wrap(&alice.keys, bob.pk(), &Envelope::control("request_cancelled").encode(), YEAR_2100, None).unwrap();
        bob.receive(&cancel.to_peer).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        bare_text(&alice, &bob, "one", 1_000_002).await;
        bare_text(&alice, &bob, "two", 1_000_003).await;
        let shown = visible(&bob, &alice).await;
        assert_eq!(count(&shown, &["one", "two"]), 1, "{shown:?}");
        assert!(shown.contains(&"hello".to_string()));
        // "two" is held, not shown; her accept ends nothing and frees nothing.
        assert_eq!(held_count(&bob, &alice).await, 1);
        let accept = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_accept").encode(), YEAR_2100, None).unwrap();
        bob.receive(&accept.to_peer).await;
        assert_eq!(count(&visible(&bob, &alice).await, &["one", "two"]), 1);

        // Withdrawn first, before anything of hers is here: a stranger's
        // signal is not heard and keeps no row, so her first text is the
        // request and the rest wait held, a backdated one too.
        let alice = gated().await;
        let bob = gated().await;
        let cancel = wrap(&alice.keys, bob.pk(), &Envelope::control("request_cancelled").encode(), YEAR_2100, None).unwrap();
        assert!(bob.receive(&cancel.to_peer).await.is_empty());
        assert_eq!(dm_relations::end_pending(bob.dm.store(), alice.pk().as_hex(), None).await.unwrap(), 0, "no end waits");
        for (i, text) in ["a", "b", "c", "d"].into_iter().enumerate() {
            bare_text(&alice, &bob, text, 1_000_001 + i as i64).await;
        }
        let shown = visible(&bob, &alice).await;
        assert_eq!(count(&shown, &["a", "b", "c", "d"]), 1, "{shown:?}");
        assert_eq!(held_count(&bob, &alice).await, 3);
        bare_text(&alice, &bob, "older", 1_000_000).await;
        assert_eq!(held_count(&bob, &alice).await, 4);
        assert!(!visible(&bob, &alice).await.contains(&"older".to_string()));
    }

    #[tokio::test]
    async fn a_far_future_request_then_my_decline_or_removal_lets_nothing_more_through() {
        for action in [Action::Decline, Action::Remove] {
            let alice = gated().await;
            let bob = gated().await;
            bare_text(&alice, &bob, "from 2100", YEAR_2100).await;
            assert_eq!(mode(&bob, &alice).await, "request_received", "{action:?}");
            bob.dm.act(&bob.keys, &alice.pk(), action).await.unwrap();
            // After a removal the floor is capped at Bob's clock plus the
            // skew, so the row from 2100 still counts.
            bare_text(&alice, &bob, "one", 1_000_002).await;
            bare_text(&alice, &bob, "two", 1_000_003).await;
            let shown = visible(&bob, &alice).await;
            assert_eq!(count(&shown, &["from 2100", "one", "two"]), 1, "{action:?}: {shown:?}");
            assert!(shown.contains(&"from 2100".to_string()), "{action:?}");
        }
    }

    #[tokio::test]
    async fn a_bare_text_after_my_decline_is_dropped() {
        let alice = gated().await;
        let bob = gated().await;
        let device2 = gated_with(bob.keys.clone()).await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        for d in [&bob, &device2] {
            d.receive(&peer_event(&p)).await;
            d.receive(&for_peer(&p.followups)[0]).await;
        }
        let decline = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
        // My other device learns the no from its copy: no floor there either.
        device2.receive(&own_copy(&decline.outbounds)).await;
        for d in [&bob, &device2] {
            assert_eq!(mode(d, &alice).await, "request_declined_by_me");
            // Her client sends no control signals: a second message is not a
            // new request, and it does not undo my no.
            assert!(bare_text(&alice, d, "but listen", 1_000_050).await.is_empty());
            assert!(!visible(d, &alice).await.contains(&"but listen".to_string()));
            assert_eq!(mode(d, &alice).await, "request_declined_by_me");
        }
    }

    /// One sync brings her new request before the withdrawal it follows
    /// (wraps come in any order): the text is held, not lost, and the late
    /// `request_cancelled` (older than the new accept) lets it through.
    #[tokio::test]
    async fn a_new_request_before_the_withdrawal_it_follows_is_delivered() {
        for accept_first in [false, true] {
            let case = format!("accept first: {accept_first}");
            let alice = gated().await;
            let bob = gated().await;
            deliver_request(&alice, &bob, "hi", false).await;
            let w = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            let withdrawal = for_peer(&w.outbounds);
            assert_eq!(withdrawal.len(), 1, "{case}");
            deliver_request(&alice, &bob, "second try", accept_first).await;
            assert!(!visible(&bob, &alice).await.contains(&"second try".to_string()), "{case}: held until it is known to be new");
            assert_eq!(held_count(&bob, &alice).await, 1, "{case}");
            let fx = bob.receive(&withdrawal[0]).await;
            assert!(names(&fx).contains(&"dm.message".to_string()), "{case}: {:?}", names(&fx));
            assert!(!names(&fx).contains(&"notify".to_string()), "{case}: a request is not a notification");
            assert_eq!(request_events(&fx).len(), 1, "{case}: told as a request");
            assert_eq!(held_count(&bob, &alice).await, 0, "{case}");
            assert!(visible(&bob, &alice).await.contains(&"hi".to_string()), "{case}: the old request stays");
            new_request_stands(&alice, &bob, "second try", &case).await;
        }
    }

    /// She removed me after my no; her new request comes before her
    /// removal: held, then shown when the removal comes.
    #[tokio::test]
    async fn a_new_request_before_the_removal_after_my_no_is_delivered() {
        for accept_first in [false, true] {
            let case = format!("accept first: {accept_first}");
            let alice = gated().await;
            let bob = gated().await;
            deliver_request(&alice, &bob, "hi", false).await;
            let d = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
            for s in for_peer(&d.outbounds) {
                alice.receive(&s).await;
            }
            let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            let removal = for_peer(&r.outbounds);
            assert_eq!(removal.len(), 1, "{case}");
            deliver_request(&alice, &bob, "please reconsider", accept_first).await;
            assert!(!visible(&bob, &alice).await.contains(&"please reconsider".to_string()), "{case}");
            bob.receive(&removal[0]).await;
            new_request_stands(&alice, &bob, "please reconsider", &case).await;
        }
    }

    /// Her withdrawal comes first, while nothing of hers is here: a
    /// stranger's signal before any word of theirs is not heard and keeps
    /// no row, so the old "hi" is the request and the new one waits held,
    /// as a second message does.
    #[tokio::test]
    async fn a_withdrawal_before_any_word_of_a_stranger_is_not_heard() {
        for new_accept_first in [false, true] {
            let case = format!("new accept first: {new_accept_first}");
            let alice = gated().await;
            let bob = gated().await;
            let hi = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
            let w = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
            let again = alice.dm.prepare_text(&alice.keys, &bob.pk(), "second try", None).await.unwrap();
            assert!(again.became_contact, "{case}");
            assert!(bob.receive(&for_peer(&w.outbounds)[0]).await.is_empty(), "{case}");
            if new_accept_first {
                assert!(bob.receive(&for_peer(&again.followups)[0]).await.is_empty(), "{case}");
            }
            assert!(dm_relations::get(bob.dm.store(), alice.pk().as_hex(), None).await.unwrap().is_none(), "{case}: no row of her yet");
            bob.receive(&peer_event(&hi)).await;
            bob.receive(&for_peer(&hi.followups)[0]).await;
            bob.receive(&peer_event(&again)).await;
            if !new_accept_first {
                bob.receive(&for_peer(&again.followups)[0]).await;
            }
            let shown = visible(&bob, &alice).await;
            assert!(shown.contains(&"hi".to_string()) && !shown.contains(&"second try".to_string()), "{case}: {shown:?}");
            assert_eq!(held_count(&bob, &alice).await, 1, "{case}");
            new_request_stands(&alice, &bob, "hi", &case).await;
        }
    }

    /// The one message per episode holds with held rows: a third text in
    /// the same episode stays held, and a signal that ends nothing (her
    /// accept, her block and unblock) lets nothing more through.
    #[tokio::test]
    async fn a_third_text_of_the_episode_stays_held_through_signals_that_end_nothing() {
        let alice = gated().await;
        let bob = gated().await;
        deliver_request(&alice, &bob, "hi", false).await;
        let d = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
        for s in for_peer(&d.outbounds) {
            alice.receive(&s).await;
        }
        let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        let again = alice.dm.prepare_text(&alice.keys, &bob.pk(), "please reconsider", None).await.unwrap();
        let third = wrap(&alice.keys, bob.pk(), &Envelope::text("and also").encode(), again.message.created_at + 5, None).unwrap();
        bob.receive(&peer_event(&again)).await;
        bob.receive(&third.to_peer).await;
        assert_eq!(held_count(&bob, &alice).await, 2);
        bob.receive(&for_peer(&r.outbounds)[0]).await;
        let shown = visible(&bob, &alice).await;
        assert_eq!(count(&shown, &["please reconsider", "and also"]), 1, "{shown:?}");
        assert!(shown.contains(&"please reconsider".to_string()), "the oldest held one is the request");
        assert!(dm_held::is_held(bob.dm.store(), third.rumor_id.as_hex()).await.unwrap());

        let t = again.message.created_at + 5;
        for (i, action) in ["dm_accept", "dm_block", "dm_unblock", "dm_accept"].into_iter().enumerate() {
            let s = wrap(&alice.keys, bob.pk(), &Envelope::control(action).encode(), t + 10 + i as i64, None).unwrap();
            bob.receive(&s.to_peer).await;
        }
        let shown = visible(&bob, &alice).await;
        assert!(!shown.contains(&"and also".to_string()), "{shown:?}");
        assert!(dm_held::is_held(bob.dm.store(), third.rumor_id.as_hex()).await.unwrap());
    }

    /// The new request came first and is shown; a text after it is held.
    /// Her late withdrawal raises the floor only to itself, the request
    /// stays above it, so nothing more is let through; her old "hi", dated
    /// before the withdrawal, is from the ended episode and is dropped.
    #[tokio::test]
    async fn a_late_withdrawal_after_the_new_request_frees_nothing_more() {
        let alice = gated().await;
        let bob = gated().await;
        let hi = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        let w = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        let again = alice.dm.prepare_text(&alice.keys, &bob.pk(), "second try", None).await.unwrap();
        bob.receive(&peer_event(&again)).await;
        bob.receive(&for_peer(&again.followups)[0]).await;
        let more = wrap(&alice.keys, bob.pk(), &Envelope::text("more").encode(), again.message.created_at + 5, None).unwrap();
        bob.receive(&more.to_peer).await;
        assert_eq!(held_count(&bob, &alice).await, 1);
        bob.receive(&for_peer(&w.outbounds)[0]).await;
        bob.receive(&peer_event(&hi)).await;
        let shown = visible(&bob, &alice).await;
        assert!(shown.contains(&"second try".to_string()), "{shown:?}");
        assert_eq!(count(&shown, &["hi", "more"]), 0, "{shown:?}");
        assert!(dm_held::is_held(bob.dm.store(), more.rumor_id.as_hex()).await.unwrap());
        new_request_stands(&alice, &bob, "second try", "late withdrawal").await;
    }

    /// A stranger's second text is held; my approval (here or from my other
    /// device), my block and deleting the chat purge it.
    #[tokio::test]
    async fn held_rows_are_shown_on_my_accept_and_purged_on_block_and_chat_deletion() {
        for how in ["accept", "accept elsewhere", "block", "block elsewhere", "delete"] {
            let alice = gated().await;
            let bob = gated().await;
            let device2 = gated_with(bob.keys.clone()).await;
            for d in [&bob, &device2] {
                bare_text(&alice, d, "hello", 1_000_001).await;
                bare_text(&alice, d, "hello?", 1_000_002).await;
                assert_eq!(held_count(d, &alice).await, 1, "{how}");
                assert_eq!(mode(d, &alice).await, "request_received", "{how}");
            }
            let target = if how.ends_with("elsewhere") { &device2 } else { &bob };
            match how {
                "delete" => bob.dm.delete_chat(&chats::dm_chat_id(alice.pk().as_hex(), None)).await.unwrap(),
                _ => {
                    let action = if how.starts_with("accept") { Action::Accept } else { Action::Block };
                    let out = bob.dm.act(&bob.keys, &alice.pk(), action).await.unwrap();
                    device2.receive(&own_copy(&out.outbounds)).await;
                }
            }
            assert_eq!(held_count(target, &alice).await, 0, "{how}");
            assert_eq!(held_count(&bob, &alice).await, 0, "{how}");
            let rows = repo::list(target.dm.store(), &chats::dm_chat_id(alice.pk().as_hex(), None), None, 100, false).await.unwrap();
            let shown = rows.iter().any(|m| m.text.as_deref() == Some("hello?") && !m.is_hidden);
            // Accepted: what waited is theirs to have said, in its order.
            // Blocked or deleted: never shown.
            assert_eq!(shown, how.starts_with("accept"), "{how}");
        }
    }

    /// A wrap of `from` to `to` with any envelope, at the rumor time `at`.
    async fn deliver(from: &Party, to: &Party, envelope: &Envelope, at: i64) -> Vec<Effect> {
        let w = wrap(&from.keys, to.pk(), &envelope.encode(), at, None).unwrap();
        to.receive(&w.to_peer).await
    }

    /// Before approval a stranger says a short plain text or nothing: a
    /// file, a card, an unknown type, a text with a link or a long one is
    /// dropped and never held, whether first or second, and so is an edit
    /// or a delete, which would put into their one text what the gate
    /// keeps out of it; my contact sends what they like.
    #[tokio::test]
    async fn only_a_short_plain_text_of_a_stranger_gets_through_or_is_held() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        let card = Envelope::contact(serde_json::json!({ "pubkey": "ab".repeat(32), "name": "anna" }));
        let file = Envelope::new("media").with("kind", "image").with("name", "cat.png").with("key", "k");
        let odd = Envelope::new("poll").with("text", "vote");
        let long = Envelope::text(&"я".repeat(crate::relationship::MAX_REQUEST_CHARS + 1));
        let linked = Envelope::text("add me: NOSTR:npub1qqqq");
        let edit = Envelope::edit("x", "see https://evil.example");
        let delete = Envelope::delete("x");
        let rows = || repo::count_in_chat(bob.dm.store(), &chat_id);
        for (what, e) in [("card", &card), ("file", &file), ("unknown", &odd), ("long", &long), ("link", &linked), ("edit", &edit), ("delete", &delete)] {
            assert!(deliver(&alice, &bob, e, 1_000_001).await.is_empty(), "{what}: first");
            assert!(bob.dm.chat(&chat_id).await.unwrap().is_none(), "{what}: no chat");
            assert_eq!(dm_held::count(bob.dm.store(), &chat_id).await.unwrap(), 0, "{what}: not held");
            assert_eq!(rows().await.unwrap(), 0, "{what}: no row");
            assert_eq!(mode(&bob, &alice).await, "first_contact", "{what}: nothing is implied");
        }
        // The longest allowed text is a request; after it, the rest are
        // still dropped, a second plain text is held.
        let longest = "я".repeat(crate::relationship::MAX_REQUEST_CHARS);
        assert!(!bare_text(&alice, &bob, &longest, 1_000_002).await.is_empty());
        assert_eq!(mode(&bob, &alice).await, "request_received");
        let request_id = incoming(&bob, &alice.pk()).await[0].id.clone();
        let edit = Envelope::edit(&request_id, "see https://evil.example");
        let short_edit = Envelope::edit(&request_id, "a plain edit");
        let delete = Envelope::delete(&request_id);
        let stored = rows().await.unwrap();
        for (what, e) in [("card", &card), ("file", &file), ("unknown", &odd), ("long", &long), ("link", &linked), ("edit", &edit), ("plain edit", &short_edit), ("delete", &delete)] {
            assert!(deliver(&alice, &bob, e, 1_000_003).await.is_empty(), "{what}: second");
            assert_eq!(dm_held::count(bob.dm.store(), &chat_id).await.unwrap(), 0, "{what}: not held");
            assert_eq!(rows().await.unwrap(), stored, "{what}: no row");
        }
        let shown = incoming(&bob, &alice.pk()).await;
        assert_eq!((shown[0].text.as_deref(), shown[0].deleted), (Some(longest.as_str()), false), "the request stands as it came");
        assert_eq!(bob.dm.requests(None, 10).await.unwrap()[0].text, longest);
        bare_text(&alice, &bob, "plain again", 1_000_004).await;
        assert_eq!(dm_held::count(bob.dm.store(), &chat_id).await.unwrap(), 1, "a plain text is held");

        // Approved: everything comes through, links too, in an edit as well.
        bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        assert!(!deliver(&alice, &bob, &linked, 1_000_005).await.is_empty());
        assert!(!deliver(&alice, &bob, &file, 1_000_006).await.is_empty());
        assert!(!deliver(&alice, &bob, &odd, 1_000_007).await.is_empty());
        // The request, the plain text held behind it (shown by the accept),
        // and the three that came after.
        assert_eq!(incoming(&bob, &alice.pk()).await.len(), 5);
        assert!(!deliver(&alice, &bob, &edit, 1_000_008).await.is_empty());
        assert_eq!(incoming(&bob, &alice.pk()).await[0].text.as_deref(), Some("see https://evil.example"));
    }

    /// The text a request is let in with is all it ever holds: an edit of
    /// it that overtook the text on the wire is judged as one coming now.
    #[tokio::test]
    async fn an_edit_that_overtakes_the_request_text_does_not_rewrite_it() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        // Alice is Bob's contact once he wrote to her: her edits are taken,
        // one that overtakes its text too (`edit_that_overtakes_its_target_is_applied_on_arrival`).
        // A stranger's overtaking edit is dropped like any of theirs, so
        // nothing waits for the text; and were one waiting from a time she
        // was a contact, the text she puts in is held to the gate.
        let text = wrap(&alice.keys, bob.pk(), &Envelope::text("hello").encode(), 1_000_001, None).unwrap();
        let id = text.rumor_id.as_hex().to_string();
        assert!(deliver(&alice, &bob, &Envelope::edit(&id, "see https://evil.example"), 1_000_002).await.is_empty());
        assert_eq!(repo::count_in_chat(bob.dm.store(), &chat_id).await.unwrap(), 0, "nothing waits");
        bob.receive(&text.to_peer).await;
        assert_eq!(incoming(&bob, &alice.pk()).await[0].text.as_deref(), Some("hello"));
        assert_eq!(bob.dm.requests(None, 10).await.unwrap()[0].text, "hello");
    }

    /// A decision taken here is dated after the last one this device knows,
    /// a copy from a device whose clock runs ahead included: the copy of it
    /// stands on that device too, and the devices agree.
    #[tokio::test]
    async fn my_decision_after_a_copy_from_a_clock_ahead_is_dated_after_it() {
        let alice = gated().await;
        let bob = gated().await;
        let desktop = gated_with(bob.keys.clone()).await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        for device in [&bob, &desktop] {
            device.receive(&peer_event(&p)).await;
            device.receive(&for_peer(&p.followups)[0]).await;
        }
        // The phone's clock runs ten minutes ahead of the desktop's.
        bob.clock.0.store(1_000_600, Ordering::SeqCst);
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        desktop.receive(&own_copy(&acc.outbounds)).await;
        assert_eq!(mode(&desktop, &alice).await, "full_chat");
        assert_eq!(desktop.dm.load_relation(&alice.pk()).await.unwrap().decided_at, 1_000_600);
        // Within those ten minutes the desktop blocks her: dated after the
        // accept, not by the desktop's clock, so the phone takes it.
        let blk = desktop.dm.act(&desktop.keys, &alice.pk(), Action::Block).await.unwrap();
        let desk = desktop.dm.load_relation(&alice.pk()).await.unwrap();
        assert!(desk.decided_at > 1_000_600, "{}", desk.decided_at);
        assert_eq!(desk.last_my_signal_at, desk.decided_at);
        bob.receive(&own_copy(&blk.outbounds)).await;
        assert!(bob.dm.load_relation(&alice.pk()).await.unwrap().blocked, "the phone follows");
        assert_eq!(mode(&bob, &alice).await, mode(&desktop, &alice).await);
    }

    /// A stranger writes; a request lands in the queue, told by its event,
    /// shown by `requests` with its text and what is held behind it.
    #[tokio::test]
    async fn the_queue_lists_requests_newest_first_with_their_text() {
        let bob = gated().await;
        let alice = gated().await;
        let carol = gated().await;
        bare_text(&alice, &bob, "hi, I am Alice", 1_000_001).await;
        bare_text(&alice, &bob, "still here", 1_000_002).await;
        bare_text(&carol, &bob, "hi, I am Carol", 1_000_010).await;
        assert_eq!(bob.dm.requests_count().await.unwrap(), 2);
        let q = bob.dm.requests(None, 10).await.unwrap();
        assert_eq!(q.len(), 2);
        assert_eq!((q[0].peer.as_str(), q[0].text.as_str(), q[0].at, q[0].held), (carol.pk().as_hex(), "hi, I am Carol", 1_000_010, 0));
        assert_eq!((q[1].peer.as_str(), q[1].text.as_str(), q[1].at, q[1].held), (alice.pk().as_hex(), "hi, I am Alice", 1_000_001, 1));
        assert_eq!(q[0].chat_id, chats::dm_chat_id(carol.pk().as_hex(), None));
        assert!(q[0].name.starts_with("npub1") && q[0].name.contains('…'), "a short npub without a profile: {}", q[0].name);
        assert_eq!(bob.dm.requests(Some(q[0].at), 10).await.unwrap().len(), 1, "paged by `at`");
        assert_eq!(bob.dm.requests(Some(q[1].at), 10).await.unwrap().len(), 0);
        // Declined: out of the queue; the event says how many are left.
        let d = bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
        assert!(d.events.iter().any(|e| e.name == UI_EVENT_DM_REQUEST && e.payload["pending"] == 1), "{:?}", d.events);
        assert_eq!(bob.dm.requests(None, 10).await.unwrap().len(), 1);
        // Blocked: out of the queue.
        let b = bob.dm.act(&bob.keys, &carol.pk(), Action::Block).await.unwrap();
        assert!(b.events.iter().any(|e| e.name == UI_EVENT_DM_REQUEST && e.payload["pending"] == 0), "{:?}", b.events);
        assert_eq!(bob.dm.requests_count().await.unwrap(), 0);
        // A second block decides nothing anew: no second event.
        let again = bob.dm.act(&bob.keys, &carol.pk(), Action::Block).await.unwrap();
        assert!(again.events.is_empty(), "{:?}", again.events);
    }

    /// A request that waited longer than the term runs out: the chat goes
    /// as if deleted, the key is shut until I add it, nothing is sent.
    #[tokio::test]
    async fn a_request_runs_out_after_the_term_and_its_key_is_shut() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        bare_text(&alice, &bob, "hello", 1_000_001).await;
        bare_text(&alice, &bob, "hello?", 1_000_002).await;
        assert_eq!(held_count(&bob, &alice).await, 1);
        let week = 7 * 86_400;
        assert!(bob.dm.sweep_requests(1_000_001 + week - 1).await.unwrap().is_empty(), "not yet");
        assert_eq!(mode(&bob, &alice).await, "request_received");
        let fx = bob.dm.sweep_requests(1_000_001 + week).await.unwrap();
        assert!(names(&fx).contains(&"dm.relationship".to_string()), "{:?}", names(&fx));
        assert_eq!(request_events(&fx).len(), 1, "{:?}", names(&fx));
        assert_eq!(request_events(&fx)[0]["pending"], 0);
        assert!(sends(&fx).is_empty(), "the peer is told nothing");
        assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none(), "the chat is gone");
        assert_eq!(held_count(&bob, &alice).await, 0);
        let r = bob.dm.load_relation(&alice.pk()).await.unwrap();
        assert_eq!((r.my_contact, r.peer_signal), (crate::relationship::MyContact::Expired, crate::relationship::PeerSignal::Approved));
        assert_eq!(r.decided_at, 1_000_001 + week, "decided here, at the sweep");
        assert!(bob.dm.sweep_requests(2_000_000).await.unwrap().is_empty(), "once");

        // Whatever she sends now is dropped without a trace; her signals
        // change nothing of what the screen shows.
        assert!(bare_text(&alice, &bob, "are you there?", 1_000_100).await.is_empty());
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none());
        let accept = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_accept").encode(), 1_000_101, None).unwrap();
        bob.receive(&accept.to_peer).await;
        assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
        assert_eq!(bob.dm.requests_count().await.unwrap(), 0);
        assert_eq!(reason(bob.dm.prepare_text(&bob.keys, &alice.pk(), "hi", None).await.unwrap_err()), "dm_declined_by_me");

        // Only my own "Add" opens the way back, and tells her.
        bob.clock.0.store(1_000_200, Ordering::SeqCst);
        let add = bob.dm.act(&bob.keys, &alice.pk(), Action::Request).await.unwrap();
        assert_eq!(for_peer(&add.outbounds).len(), 1);
        assert_eq!(add.relation.mode, "full_chat", "her approval was still there");
        assert!(!bare_text(&alice, &bob, "finally", 1_000_201).await.is_empty());
        assert!(visible(&bob, &alice).await.contains(&"finally".to_string()));
    }

    /// The term is a setting: `0` keeps requests for good; the setting is
    /// read back as set, and a wrong value is refused.
    #[tokio::test]
    async fn the_term_of_requests_is_a_setting() {
        let alice = gated().await;
        let bob = gated().await;
        assert_eq!(bob.dm.dm_settings().await.unwrap(), DmSettings { dm_from: "anyone".into(), keep_days: 7 });
        bob.dm.dm_settings_set(DmSettings { dm_from: "anyone".into(), keep_days: 0 }).await.unwrap();
        assert_eq!(bob.dm.dm_settings().await.unwrap().keep_days, 0);
        bare_text(&alice, &bob, "hello", 1_000_001).await;
        assert!(bob.dm.sweep_requests(1_000_001 + 400 * 86_400).await.unwrap().is_empty(), "never runs out");
        assert_eq!(mode(&bob, &alice).await, "request_received");
        bob.dm.dm_settings_set(DmSettings { dm_from: "anyone".into(), keep_days: 3 }).await.unwrap();
        assert!(bob.dm.sweep_requests(1_000_001 + 2 * 86_400).await.unwrap().is_empty());
        assert_eq!(bob.dm.sweep_requests(1_000_001 + 3 * 86_400).await.unwrap().len(), 2);
        assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
        assert!(bob.dm.dm_settings_set(DmSettings { dm_from: "friends".into(), keep_days: 3 }).await.is_err());
        assert_eq!(bob.dm.dm_settings().await.unwrap().dm_from, "anyone");
    }

    /// `MAX_REQUESTS` requests of made-up keys, the `i`th active at
    /// `900_000 + i`: the queue is full, nothing over.
    async fn fill_queue(bob: &Party) {
        add_requests(bob, 1..=MAX_REQUESTS, 900_000).await;
        assert_eq!(bob.dm.requests_count().await.unwrap() as i64, MAX_REQUESTS);
        assert!(bob.dm.sweep_requests(1_000_000).await.unwrap().is_empty(), "full, not over");
    }

    /// Requests of made-up keys, the `i`th active at `base + i`.
    async fn add_requests(bob: &Party, keys: std::ops::RangeInclusive<i64>, base: i64) {
        for i in keys {
            let peer = format!("{i:064x}");
            dm_relations::put(
                bob.dm.store(),
                &dm_relations::RelationRow {
                    peer_pubkey: peer.clone(),
                    server_id: String::new(),
                    my_contact: "none".into(),
                    blocked: false,
                    peer_signal: "approved".into(),
                    was_ever_mutual: false,
                    last_signal_at: 0,
                    last_my_signal_at: 0,
                    request_floor: 0,
                    decided_at: 0,
                    created_at: 0,
                    updated_at: 0,
                },
            )
            .await
            .unwrap();
            chats::ensure_dm(bob.dm.store(), &peer, None).await.unwrap();
            chats::touch(bob.dm.store(), &chats::dm_chat_id(&peer, None), base + i, Some("hi"), true).await.unwrap();
        }
    }

    /// Whether the `i`th made-up request of `fill_queue` was pushed out:
    /// its chat gone, its request forgotten, the key not shut.
    async fn pushed_out(bob: &Party, i: i64) -> bool {
        let peer = format!("{i:064x}");
        let r = dm_relations::get(bob.dm.store(), &peer, None).await.unwrap().unwrap();
        bob.dm.chat(&chats::dm_chat_id(&peer, None)).await.unwrap().is_none() && r.my_contact == "none" && r.peer_signal == "none"
    }

    /// The queue holds `MAX_REQUESTS`: the one past it pushes the request
    /// with the oldest activity out, as it lands. Pushed out is no decision
    /// of mine: nothing is dated, nothing is owed to my other devices.
    #[tokio::test]
    async fn the_request_past_the_size_of_the_queue_pushes_the_oldest_out() {
        let bob = gated().await;
        fill_queue(&bob).await;
        let alice = gated().await;
        let fx = bare_text(&alice, &bob, "one more", 1_000_001).await;
        assert_eq!(bob.dm.requests_count().await.unwrap() as i64, MAX_REQUESTS);
        assert!(pushed_out(&bob, 1).await, "the oldest is gone");
        assert_eq!(dm_relations::get(bob.dm.store(), &format!("{:064x}", 1), None).await.unwrap().unwrap().decided_at, 0);
        assert_eq!(request_events(&fx).len(), 2, "told as it lands and as the oldest goes: {:?}", names(&fx));
        assert_eq!(request_events(&fx).last().unwrap()["pending"], MAX_REQUESTS);
        assert_eq!(mode(&bob, &alice).await, "request_received", "the new one stays");
    }

    /// A wave of throwaway keys pushes an honest stranger out of the queue:
    /// her chat goes, but her key is not shut, and her next text is a new
    /// request, while what she wrote before stays out.
    #[tokio::test]
    async fn a_stranger_pushed_out_by_the_cap_can_write_again() {
        let bob = gated().await;
        let alice = gated().await;
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        bare_text(&alice, &bob, "hello, it is Alice", 1_000_001).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        // The wave: more requests than the queue holds, all newer.
        add_requests(&bob, 1..=MAX_REQUESTS, 1_000_100).await;
        let fx = bob.dm.sweep_requests(1_000_100).await.unwrap();
        assert!(sends(&fx).is_empty(), "she is told nothing");
        assert_eq!(bob.dm.requests_count().await.unwrap() as i64, MAX_REQUESTS);
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none(), "her chat went");
        let r = bob.dm.load_relation(&alice.pk()).await.unwrap();
        assert_eq!((r.my_contact, r.peer_signal), (crate::relationship::MyContact::None, crate::relationship::PeerSignal::None));
        assert_eq!(mode(&bob, &alice).await, "first_contact", "not shut");
        assert!(!bob.dm.relations_owed().await.unwrap(), "no decision of mine");

        // Her old text again (another relay): it stays out.
        assert!(bare_text(&alice, &bob, "hello, it is Alice", 1_000_001).await.is_empty());
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none());
        // Her new text is a new request, with the signals as a request has.
        alice.clock.0.store(1_000_500, Ordering::SeqCst);
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hello again", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.receive(&for_peer(&p.followups)[0]).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        assert_eq!(visible(&bob, &alice).await, vec!["[request_received]", "hello again"]);
        assert!(bob.dm.requests(None, 500).await.unwrap().iter().any(|q| q.peer == alice.pk().as_hex() && q.text == "hello again"));
        assert!(pushed_out(&bob, 1).await, "the oldest of the wave made room for her");
    }

    /// A request that comes back by a signal, not by a text (the peer's
    /// fresh accept after my no, my unblock on another device), counts
    /// toward the size of the queue the same: the oldest goes at once.
    #[tokio::test]
    async fn a_request_back_by_a_signal_keeps_the_queue_to_its_size() {
        let bob = gated().await;
        let desktop = gated_with(bob.keys.clone()).await;
        let alice = gated().await;
        let carol = gated().await;
        // Alice asked and was declined; Carol asked and was blocked, on
        // the phone, which the desktop heard of.
        bare_text(&alice, &bob, "hi", 1_000_001).await;
        bob.dm.act(&bob.keys, &alice.pk(), Action::Decline).await.unwrap();
        bare_text(&carol, &bob, "hi", 1_000_002).await;
        bare_text(&carol, &desktop, "hi", 1_000_002).await;
        let blk = bob.dm.act(&bob.keys, &carol.pk(), Action::Block).await.unwrap();
        desktop.receive(&own_copy(&blk.outbounds)).await;
        assert_eq!(bob.dm.requests_count().await.unwrap(), 0);
        fill_queue(&bob).await;

        let accept = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_accept").encode(), 1_000_010, None).unwrap();
        let fx = bob.receive(&accept.to_peer).await;
        assert_eq!(mode(&bob, &alice).await, "request_received", "a fresh accept after my no asks again");
        assert_eq!(bob.dm.requests_count().await.unwrap() as i64, MAX_REQUESTS);
        assert!(pushed_out(&bob, 1).await, "the oldest went for her");
        assert_eq!(request_events(&fx).len(), 2, "{:?}", names(&fx));

        bob.clock.0.store(1_000_020, Ordering::SeqCst);
        desktop.clock.0.store(1_000_020, Ordering::SeqCst);
        let unb = desktop.dm.act(&desktop.keys, &carol.pk(), Action::Unblock).await.unwrap();
        let fx = bob.receive(&own_copy(&unb.outbounds)).await;
        // Blocking a stranger took her chat with it; the unblock lets her
        // write anew but brings nothing back, so the queue stays as it was.
        assert!(bob.dm.chat(&chats::dm_chat_id(carol.pk().as_hex(), None)).await.unwrap().is_none(), "her chat went with the block");
        assert_eq!(bob.dm.requests_count().await.unwrap() as i64, MAX_REQUESTS);
        assert!(!pushed_out(&bob, 2).await, "nothing came back, nothing went");
        assert!(!request_events(&fx).is_empty(), "{:?}", names(&fx));
    }

    /// A request whose text is dated in the future ages by my clock: it
    /// runs out at the term like any other, and the one the queue places
    /// it by is told apart from the time of its text.
    #[tokio::test]
    async fn a_request_dated_in_the_future_ages_by_my_clock() {
        let alice = gated().await;
        let bob = gated().await;
        let wall = wall_now();
        bare_text(&alice, &bob, "from 2100", YEAR_2100).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
        let q = bob.dm.requests(None, 10).await.unwrap();
        assert_eq!(q[0].at, YEAR_2100, "the text keeps its time");
        assert!(q[0].cursor >= wall && q[0].cursor <= wall_now(), "{}: placed by when it came here", q[0].cursor);
        let week = 7 * 86_400;
        assert!(bob.dm.sweep_requests(q[0].cursor + week - 1).await.unwrap().is_empty(), "not yet");
        assert_eq!(request_events(&bob.dm.sweep_requests(q[0].cursor + week).await.unwrap()).len(), 1, "run out at the term");
        assert_eq!(mode(&bob, &alice).await, "request_declined_by_me");
    }

    /// The queue pages by where it places a request, not by the time of
    /// its text: the two part when the text is gone (removed for me), and
    /// paging by the text would skip what came between.
    #[tokio::test]
    async fn the_queue_pages_past_a_request_whose_text_is_gone() {
        let bob = gated().await;
        let (alice, carol, dave) = (gated().await, gated().await, gated().await);
        bare_text(&alice, &bob, "a", 1_000_001).await;
        bare_text(&carol, &bob, "c", 1_000_002).await;
        bare_text(&dave, &bob, "d", 1_000_003).await;
        let id = incoming(&bob, &carol.pk()).await[0].id.clone();
        bob.dm.delete_local(&id).await.unwrap();
        let first = bob.dm.requests(None, 1).await.unwrap();
        assert_eq!((first[0].peer.as_str(), first[0].text.as_str(), first[0].at), (carol.pk().as_hex(), "", 1_000_002));
        assert!(first[0].cursor > first[0].at, "placed by when this device made her chat, nothing of hers being shown");
        let peers = |q: Vec<RequestView>| q.into_iter().map(|r| r.peer).collect::<Vec<_>>();
        let rest = bob.dm.requests(Some(first[0].cursor), 10).await.unwrap();
        assert_eq!(peers(rest), vec![dave.pk().as_hex().to_string(), alice.pk().as_hex().to_string()], "nothing skipped");
        assert_eq!(bob.dm.requests(Some(first[0].at), 10).await.unwrap().len(), 1, "by the time of the text Dave would be skipped");
    }

    /// Messages from my contacts only: a stranger's text and signals are
    /// dropped without a trace; my contacts, and whom I added, get through.
    #[tokio::test]
    async fn contacts_only_leaves_no_trace_of_a_stranger() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(alice.pk().as_hex(), None);
        bob.dm.dm_settings_set(DmSettings { dm_from: "contacts".into(), keep_days: 7 }).await.unwrap();
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "let me in", None).await.unwrap();
        assert!(bob.receive(&peer_event(&p)).await.is_empty());
        assert!(bob.receive(&for_peer(&p.followups)[0]).await.is_empty());
        assert!(deliver(&alice, &bob, &Envelope::edit(&p.message.id, "let me in?"), 1_000_002).await.is_empty());
        assert!(bob.dm.chat(&chat_id).await.unwrap().is_none());
        assert!(dm_relations::get(bob.dm.store(), alice.pk().as_hex(), None).await.unwrap().is_none(), "no row");
        assert_eq!(repo::count_in_chat(bob.dm.store(), &chat_id).await.unwrap(), 0, "neither her signal nor her edit left a row");
        assert_eq!(bob.dm.requests_count().await.unwrap(), 0);
        // One I asked first is my contact: her answer and her accept count.
        let (carol, dave) = (gated().await, gated().await);
        dave.dm.dm_settings_set(DmSettings { dm_from: "contacts".into(), keep_days: 7 }).await.unwrap();
        let ask = dave.dm.prepare_text(&dave.keys, &carol.pk(), "hi Carol", None).await.unwrap();
        carol.receive(&peer_event(&ask)).await;
        carol.receive(&for_peer(&ask.followups)[0]).await;
        let acc = carol.dm.act(&carol.keys, &dave.pk(), Action::Accept).await.unwrap();
        dave.receive(&for_peer(&acc.outbounds)[0]).await;
        assert_eq!(mode(&dave, &carol).await, "full_chat");
        assert!(!bare_text(&carol, &dave, "hi Dave", 1_000_050).await.is_empty());
        // A request already in the queue is kept, its peer's next text is
        // not: the setting judges what comes.
        let (erin, frank) = (gated().await, gated().await);
        bare_text(&erin, &frank, "hello", 1_000_001).await;
        frank.dm.dm_settings_set(DmSettings { dm_from: "contacts".into(), keep_days: 7 }).await.unwrap();
        assert_eq!(mode(&frank, &erin).await, "request_received");
        assert!(bare_text(&erin, &frank, "hello?", 1_000_002).await.is_empty());
        assert_eq!(held_count(&frank, &erin).await, 0, "dropped, not held");
    }

    /// My own removal of a stranger ends the episode as theirs does: what
    /// they held back is the next request.
    #[tokio::test]
    async fn my_removal_lets_the_held_text_through_as_the_next_request() {
        let alice = gated().await;
        let bob = gated().await;
        bare_text(&alice, &bob, "hello", 1_000_001).await;
        bare_text(&alice, &bob, "hello?", 1_000_002).await;
        bare_text(&alice, &bob, "hello??", 1_000_003).await;
        let out = bob.dm.act(&bob.keys, &alice.pk(), Action::Remove).await.unwrap();
        assert!(out.events.iter().any(|e| e.name == UI_EVENT_DM_MESSAGE), "{:?}", out.events);
        let shown = visible(&bob, &alice).await;
        assert_eq!(count(&shown, &["hello", "hello?", "hello??"]), 2, "{shown:?}");
        assert!(shown.contains(&"hello?".to_string()), "the oldest held: {shown:?}");
        assert_eq!(held_count(&bob, &alice).await, 1);
    }

    #[tokio::test]
    async fn block_is_absolute_and_symmetric_and_unblock_restores() {
        let (alice, bob) = mutual().await;
        let b = alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        assert_eq!(b.relation.mode, "blocked");
        assert_eq!(alice.dm.blocked_peers().await.unwrap(), vec![bob.pk().as_hex().to_string()]);
        assert_eq!(reason(alice.dm.prepare_text(&alice.keys, &bob.pk(), "x", None).await.unwrap_err()), "dm_blocked");

        // Before Bob learns about it his message is already dropped by Alice.
        let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "are you there?", None).await.unwrap();
        assert!(alice.receive(&peer_event(&m)).await.is_empty());
        assert!(!visible(&alice, &bob).await.contains(&"are you there?".to_string()));

        bob.receive(&for_peer(&b.outbounds)[0]).await;
        assert_eq!(mode(&bob, &alice).await, "blocked_by_peer");
        assert_eq!(reason(bob.dm.prepare_text(&bob.keys, &alice.pk(), "x", None).await.unwrap_err()), "dm_blocked_by_peer");
        assert_eq!(reason(bob.dm.prepare_edit(&bob.keys, &m.message.id, "y").await.unwrap_err()), "dm_blocked");

        let u = alice.dm.act(&alice.keys, &bob.pk(), Action::Unblock).await.unwrap();
        assert_eq!(u.relation.mode, "full_chat");
        let signals = for_peer(&u.outbounds);
        assert_eq!(signals.len(), 2, "unblock, then accept");
        for w in &signals {
            bob.receive(w).await;
        }
        assert_eq!(mode(&bob, &alice).await, "full_chat");
        bob.dm.prepare_text(&bob.keys, &alice.pk(), "welcome back", None).await.unwrap();
    }

    #[tokio::test]
    async fn removing_a_contact_tells_the_peer() {
        let (alice, bob) = mutual().await;
        let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        assert_eq!(r.relation.mode, "mutual_reconnect");
        bob.receive(&for_peer(&r.outbounds)[0]).await;
        assert_eq!(mode(&bob, &alice).await, "removed_by_peer");
        assert!(visible(&bob, &alice).await.contains(&"[contact_left]".to_string()));
        assert_eq!(reason(bob.dm.prepare_text(&bob.keys, &alice.pk(), "why?", None).await.unwrap_err()), "dm_contact_removed_by_peer");
        // Bob removes her too: both sides are clean.
        let r2 = bob.dm.act(&bob.keys, &alice.pk(), Action::Remove).await.unwrap();
        assert_eq!(r2.relation.mode, "both_removed");
        assert!(for_peer(&r2.outbounds).len() == 1);
    }

    /// Mutual chat with history: three texts of Alice, a reply of Bob.
    async fn talked() -> (Party, Party, Vec<Prepared>, Prepared) {
        let (alice, bob) = mutual().await;
        let mut mine = Vec::new();
        for t in ["one", "two", "three"] {
            let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), t, None).await.unwrap();
            bob.receive(&peer_event(&p)).await;
            mine.push(p);
        }
        let reply = bob.dm.prepare_text(&bob.keys, &alice.pk(), "four", None).await.unwrap();
        alice.receive(&peer_event(&reply)).await;
        (alice, bob, mine, reply)
    }

    #[tokio::test]
    async fn a_deleted_chat_stays_deleted_when_its_history_comes_back() {
        let (alice, bob, mine, reply) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.dm.delete_chat(&chat_id).await.unwrap();

        // A new session re-syncs my copies and Bob's wrap; a copy can also
        // come live (another device of mine).
        for p in &mine {
            assert!(alice.receive_from(&self_event(p), true).await.is_empty());
            assert!(alice.receive(&self_event(p)).await.is_empty());
        }
        assert!(alice.receive_from(&peer_event(&reply), true).await.is_empty());
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
        assert!(alice.dm.list_chats(true).await.unwrap().is_empty());

        // What I write after the deletion is later than it.
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "again", None).await.unwrap();
        assert!(p.message.created_at > chats::cleared_at(alice.dm.store(), &chat_id).await.unwrap());
        alice.dm.delete_chat(&chat_id).await.unwrap();

        // Bob writes after it: the chat is back with that message only.
        bob.clock.0.store(1_000_100, Ordering::SeqCst);
        let new = bob.dm.prepare_text(&bob.keys, &alice.pk(), "five", None).await.unwrap();
        alice.receive_from(&peer_event(&new), true).await;
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_some());
        assert_eq!(visible(&alice, &bob).await, vec!["five"]);
    }

    #[tokio::test]
    async fn a_message_this_device_never_had_comes_in_after_the_deletion() {
        let (alice, bob, _, reply) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        // Bob writes while Alice is away; she deletes the chat before
        // catch-up brings his message.
        let missed = bob.dm.prepare_text(&bob.keys, &alice.pk(), "are you there?", None).await.unwrap();
        alice.clock.0.store(1_000_500, Ordering::SeqCst);
        alice.dm.delete_chat(&chat_id).await.unwrap();
        assert!(missed.message.created_at < chats::cleared_at(alice.dm.store(), &chat_id).await.unwrap());

        assert!(alice.receive_from(&peer_event(&reply), true).await.is_empty(), "one she had stays gone");
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
        alice.receive_from(&peer_event(&missed), true).await;
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_some(), "one she never had brings the chat back");
        assert_eq!(visible(&alice, &bob).await, vec!["are you there?"]);
    }

    /// Deleted on the computer, the chat stays out of a phone set up
    /// afterwards: the history it catches up on brings nothing of it, and
    /// what Bob writes next is a new chat.
    #[tokio::test]
    async fn a_chat_deleted_on_one_device_stays_out_of_a_new_one() {
        let (alice, bob, mine, reply) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.dm.delete_chat_by_me(&chat_id).await.unwrap();
        assert!(alice.dm.relations_owed().await.unwrap(), "the deletion is published");

        let phone = Party::with_keys(alice.keys.clone()).await;
        let (_, events) = alice.dm.build_relations_snapshot(&alice.keys, 1_000_000).await.unwrap();
        let me = alice.keys.public_key();
        let pieces: Vec<_> = events.iter().filter_map(|e| crate::snapshot::Piece::of_json(&e.json, &me)).collect();
        let (applied, _) = phone.dm.apply_relations_snapshot(&alice.keys, &pieces).await.unwrap();
        assert!(applied.chats_changed);
        for p in &mine {
            assert!(phone.receive_from(&self_event(p), true).await.is_empty());
        }
        assert!(phone.receive_from(&peer_event(&reply), true).await.is_empty(), "the peer's history too");
        assert!(phone.dm.chat(&chat_id).await.unwrap().is_none());

        let new = bob.dm.prepare_text(&bob.keys, &alice.pk(), "five", None).await.unwrap();
        phone.receive_from(&peer_event(&new), true).await;
        assert_eq!(visible(&phone, &bob).await, vec!["five"]);
    }

    #[tokio::test]
    async fn a_message_dated_far_ahead_does_not_push_the_deletion_into_the_future() {
        let (alice, bob, _, _) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        bob.clock.0.store(2_000_000, Ordering::SeqCst);
        let ahead = bob.dm.prepare_text(&bob.keys, &alice.pk(), "from a clock far ahead", None).await.unwrap();
        alice.receive(&peer_event(&ahead)).await;
        alice.dm.delete_chat(&chat_id).await.unwrap();
        let cleared = chats::cleared_at(alice.dm.store(), &chat_id).await.unwrap();
        assert!(cleared <= 1_000_000 + chats::CLEARED_SKEW_SECS, "{cleared}");
        assert!(alice.receive_from(&peer_event(&ahead), true).await.is_empty(), "that message stays gone");

        // What I write next is dated by my clock, and Bob's history with a
        // right clock still comes in.
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "back", None).await.unwrap();
        assert!(p.message.created_at <= 1_000_000 + chats::CLEARED_SKEW_SECS + 1);
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let late = wrap(&bob.keys, alice.pk(), &Envelope::text("on time").encode(), 1_000_010, None).unwrap();
        alice.receive_from(&late.to_peer, true).await;
        let mut seen = visible(&alice, &bob).await;
        seen.sort();
        assert_eq!(seen, vec!["back", "on time"]);
    }

    #[tokio::test]
    async fn a_request_right_after_the_deletion_keeps_its_line() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.dm.delete_chat(&chat_id).await.unwrap();
        let at = chats::cleared_at(alice.dm.store(), &chat_id).await.unwrap() + 1;
        let p = wrap(&bob.keys, alice.pk(), &Envelope::text("hello").encode(), at, None).unwrap();
        alice.receive(&p.to_peer).await;
        assert_eq!(visible(&alice, &bob).await, vec!["[request_received]", "hello"]);
    }

    #[tokio::test]
    async fn removing_a_contact_does_not_bring_back_a_deleted_chat() {
        let (alice, bob, mine, _) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.dm.delete_chat(&chat_id).await.unwrap();

        let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
        assert_eq!(
            (r.relation.my_contact.as_str(), r.relation.peer_signal.as_str(), r.relation.was_ever_mutual),
            ("none", "none", true)
        );
        let told = for_peer(&r.outbounds);
        assert_eq!(told.len(), 1, "the peer is still told");
        bob.receive(&told[0]).await;
        assert_eq!(mode(&bob, &alice).await, "removed_by_peer");

        // The copy of that signal and of my texts come back: still no chat.
        assert!(alice.receive_from(&own_copy(&r.outbounds), true).await.is_empty());
        for p in &mine {
            alice.receive_from(&self_event(p), true).await;
        }
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
        alice.dm.delete_chat(&chat_id).await.unwrap();
        assert!(alice.dm.list_chats(true).await.unwrap().is_empty());
        assert_eq!(alice.dm.relation(&bob.pk()).await.unwrap().my_contact, "none");
    }

    #[tokio::test]
    async fn a_chat_deleted_after_removing_the_contact_stays_deleted() {
        let (alice, bob, mine, reply) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        let r = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        assert!(visible(&alice, &bob).await.contains(&"[contact_removed]".to_string()));
        alice.dm.delete_chat(&chat_id).await.unwrap();

        alice.receive_from(&own_copy(&r.outbounds), true).await;
        for p in &mine {
            alice.receive_from(&self_event(p), true).await;
        }
        alice.receive_from(&peer_event(&reply), true).await;
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_signal_from_before_the_deletion_counts_and_shows_nothing() {
        let (alice, bob, _, _) = talked().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        // Bob removes Alice while she is away; she deletes the chat later.
        let r = bob.dm.act(&bob.keys, &alice.pk(), Action::Remove).await.unwrap();
        alice.clock.0.store(1_000_500, Ordering::SeqCst);
        alice.dm.delete_chat(&chat_id).await.unwrap();
        alice.receive_from(&for_peer(&r.outbounds)[0], true).await;
        assert_eq!(mode(&alice, &bob).await, "removed_by_peer");
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none(), "its line is of the deleted past");
    }

    #[tokio::test]
    async fn a_message_the_gate_drops_makes_no_chat() {
        let alice = gated().await;
        let bob = gated().await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        alice.dm.delete_chat(&chat_id).await.unwrap();
        bob.clock.0.store(1_000_100, Ordering::SeqCst);
        let p = wrap(&bob.keys, alice.pk(), &Envelope::text("let me in").encode(), 1_000_100, None).unwrap();
        assert!(alice.receive(&p.to_peer).await.is_empty());
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn pending_request_is_withdrawn_quietly_or_with_notice() {
        // Added silently, never wrote: removal says nothing.
        let alice = gated().await;
        let bob = gated().await;
        let add = alice.dm.act(&alice.keys, &bob.pk(), Action::Request).await.unwrap();
        assert!(add.outbounds.is_empty(), "adding a contact is silent");
        assert!(alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap().outbounds.is_empty());

        // Wrote a request, then withdrew it.
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.receive(&for_peer(&p.followups)[0]).await;
        let w = alice.dm.act(&alice.keys, &bob.pk(), Action::Remove).await.unwrap();
        let sig = for_peer(&w.outbounds);
        assert_eq!(sig.len(), 1);
        // Bob already saw an explicit accept, so "cancelled" does not apply
        // over it; his request stays answerable until he decides.
        bob.receive(&sig[0]).await;
        assert_eq!(mode(&bob, &alice).await, "request_received");
    }

    #[tokio::test]
    async fn replayed_history_in_any_order_keeps_the_newest_signal() {
        let alice = gated().await;
        let mut bob = gated().await;
        bob.session_started_at = 2_000_000; // everything below is history
        bob.dm.act(&bob.keys, &alice.pk(), Action::Request).await.unwrap();
        let accept = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_accept").encode(), 100, None).unwrap();
        let block = wrap(&alice.keys, bob.pk(), &Envelope::control("dm_block").encode(), 200, None).unwrap();
        // Newest first, as a relay may deliver.
        assert!(sends(&bob.receive_from(&block.to_peer, true).await).is_empty());
        let fx = bob.receive_from(&accept.to_peer, true).await;
        assert!(sends(&fx).is_empty(), "historical accepts are never answered");
        assert_eq!(mode(&bob, &alice).await, "blocked_by_peer");

        // And in the natural order a historical accept is applied, silently.
        let carol = gated().await;
        let mut dave = gated().await;
        dave.session_started_at = 2_000_000;
        dave.dm.act(&dave.keys, &carol.pk(), Action::Request).await.unwrap();
        let a = wrap(&carol.keys, dave.pk(), &Envelope::control("dm_accept").encode(), 100, None).unwrap();
        assert!(sends(&dave.receive_from(&a.to_peer, true).await).is_empty());
        assert_eq!(mode(&dave, &carol).await, "full_chat");
    }

    #[tokio::test]
    async fn a_reply_from_a_client_without_signals_counts_as_approval() {
        let alice = gated().await;
        let bob = gated().await;
        alice.dm.prepare_text(&alice.keys, &bob.pk(), "hello from veydan", None).await.unwrap();
        assert_eq!(mode(&alice, &bob).await, "request_sent");
        let reply = wrap(&bob.keys, alice.pk(), "hello from another app", 1_000_100, None).unwrap();
        alice.receive(&reply.to_peer).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        alice.dm.prepare_text(&alice.keys, &bob.pk(), "nice", None).await.unwrap();
    }

    #[tokio::test]
    async fn blocked_peer_cannot_slip_in_while_i_am_offline() {
        let (alice, mut bob) = mutual().await;
        bob.dm.act(&bob.keys, &alice.pk(), Action::Block).await.unwrap();
        // Bob goes offline at 1_000_200, Alice writes at 1_000_300, Bob's
        // next session starts at 1_001_000 and sees it as history.
        bob.dm.set_unread_floor(1_000_200);
        bob.session_started_at = 1_001_000;
        let m = wrap(&alice.keys, bob.pk(), &Envelope::text("psst").encode(), 1_000_300, None).unwrap();
        assert!(bob.receive_from(&m.to_peer, true).await.is_empty());
        assert!(!visible(&bob, &alice).await.contains(&"psst".to_string()));
    }

    #[tokio::test]
    async fn my_other_device_learns_my_decisions_from_self_copies() {
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.receive(&for_peer(&p.followups)[0]).await;
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();
        let own_copy = acc.outbounds.iter().find_map(|o| match o {
            Outbound::PublishOwn { event } => Some(event.clone()),
            _ => None,
        });

        // Bob's second device saw the request and now sees Bob's accept.
        let device2 = Party::with_keys(bob.keys.clone()).await;
        device2.dm.set_gate(true);
        device2.receive(&peer_event(&p)).await;
        device2.receive(&for_peer(&p.followups)[0]).await;
        assert_eq!(device2.dm.relation(&alice.pk()).await.unwrap().mode, "request_received");
        device2.receive(&own_copy.unwrap()).await;
        assert_eq!(device2.dm.relation(&alice.pk()).await.unwrap().mode, "full_chat");
        // The first device ignores its own copy.
        assert!(bob.receive(acc.outbounds.iter().find_map(|o| match o {
            Outbound::PublishOwn { event } => Some(event),
            _ => None,
        }).unwrap()).await.is_empty());
    }

    /// A contact unblocked on one device of mine is unblocked on the other
    /// too, and stays so on both after their lists cross. It goes as two
    /// signals, the unblock and the accept that leaves the peer in a
    /// defined state; the accept is the later and is the peer's alone. Its
    /// copy, come first, made the unblock's a stale one: the other device
    /// kept the block with the time of the accept, and its list won the
    /// second over this one by strictness (ROO-1213; a build before that
    /// does so still, ROO-1229). A block taken on the other device in the
    /// second of the accept is a decision of its own and wins that second
    /// on both (ROO-1235).
    #[tokio::test]
    async fn an_unblock_holds_on_both_devices_and_a_block_in_its_second_wins() {
        use crate::snapshot::Piece;
        let (alice, bob) = mutual().await;
        // Alice's other device, running, with her list.
        let old = gated_with(alice.keys.clone()).await;
        let pieces = |events: &[WireEvent]| -> Vec<Piece> {
            events.iter().map(|e| Piece::of_json(&e.json, &alice.keys.public_key()).unwrap()).collect()
        };
        let (_, list) = alice.dm.build_relations_snapshot(&alice.keys, 1_000_000).await.unwrap();
        old.dm.apply_relations_snapshot(&alice.keys, &pieces(&list)).await.unwrap();
        assert_eq!(mode(&old, &bob).await, "full_chat");

        let copies = |outs: &[Outbound]| -> Vec<WireEvent> {
            outs.iter()
                .filter_map(|o| match o {
                    Outbound::PublishOwn { event } => Some(event.clone()),
                    _ => None,
                })
                .collect()
        };
        let cross = || async {
            let (_, theirs) = old.dm.build_relations_snapshot(&alice.keys, 1_000_000).await.unwrap();
            let (_, mine) = alice.dm.build_relations_snapshot(&alice.keys, 1_000_000).await.unwrap();
            alice.dm.apply_relations_snapshot(&alice.keys, &pieces(&theirs)).await.unwrap();
            old.dm.apply_relations_snapshot(&alice.keys, &pieces(&mine)).await.unwrap();
        };
        let block = alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        for c in copies(&block.outbounds) {
            old.receive(&c).await;
        }
        assert_eq!(mode(&old, &bob).await, "blocked");
        let unblock = alice.dm.act(&alice.keys, &bob.pk(), Action::Unblock).await.unwrap();
        assert_eq!(unblock.outbounds.len(), 3, "the unblock to Bob and to me, the accept to Bob");
        let unblock_copies = copies(&unblock.outbounds);
        assert_eq!(unblock_copies.len(), 1, "the accept is Bob's alone");
        assert_eq!(mode(&alice, &bob).await, "full_chat");
        for c in &unblock_copies {
            old.receive(c).await;
        }
        assert_eq!(mode(&old, &bob).await, "full_chat", "unblocked on the other device");
        cross().await;
        assert_eq!(mode(&alice, &bob).await, "full_chat", "the unblock holds here");
        assert_eq!(mode(&old, &bob).await, "full_chat", "and there");

        // Blocked again here, unblocked again; the other device has the
        // unblock's copy and blocks in the second of the accept.
        let block = alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        for c in copies(&block.outbounds) {
            old.receive(&c).await;
        }
        let unblock = alice.dm.act(&alice.keys, &bob.pk(), Action::Unblock).await.unwrap();
        for c in copies(&unblock.outbounds) {
            old.receive(&c).await;
        }
        assert_eq!(mode(&old, &bob).await, "full_chat");
        let block = old.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        let accept_at = alice.dm.load_relation(&bob.pk()).await.unwrap().last_my_signal_at;
        assert_eq!(old.dm.load_relation(&bob.pk()).await.unwrap().decided_at, accept_at, "the second of the accept");
        for c in copies(&block.outbounds) {
            alice.receive(&c).await;
        }
        cross().await;
        assert_eq!(mode(&alice, &bob).await, "blocked", "the block stands here");
        assert_eq!(mode(&old, &bob).await, "blocked", "and there");
    }

    fn own_copy(outs: &[Outbound]) -> WireEvent {
        outs.iter()
            .find_map(|o| match o {
                Outbound::PublishOwn { event } => Some(event.clone()),
                _ => None,
            })
            .expect("a copy for my devices")
    }

    #[tokio::test]
    async fn what_my_other_device_approves_or_removes_is_in_this_ones_book() {
        use crate::relations::UI_EVENT_DM_RELATIONSHIP;
        use messenger_contacts::UI_EVENT_CONTACTS_UPDATED;
        let alice = gated().await;
        let bob = gated().await;
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.receive(&for_peer(&p.followups)[0]).await;
        let acc = bob.dm.act(&bob.keys, &alice.pk(), Action::Accept).await.unwrap();

        // Bob's desktop: the same key, a book of its own, nothing done there.
        let desktop = gated_with(bob.keys.clone()).await;
        desktop.receive(&peer_event(&p)).await;
        desktop.receive(&for_peer(&p.followups)[0]).await;
        assert!(!desktop.contacts.is_contact(&alice.pk()).await.unwrap());
        let fx = desktop.receive(&own_copy(&acc.outbounds)).await;
        let mut told = names(&fx);
        told.sort();
        assert_eq!(told, vec![UI_EVENT_CONTACTS_UPDATED, UI_EVENT_DM_RELATIONSHIP, UI_EVENT_DM_REQUEST]);
        assert_eq!(mode(&desktop, &alice).await, "full_chat");
        let (phone, desk) = (bob.dm.load_relation(&alice.pk()).await.unwrap(), desktop.dm.load_relation(&alice.pk()).await.unwrap());
        assert_eq!(desk.decided_at, phone.decided_at, "the copy carries the time of the decision");
        assert!(phone.decided_at > 0);
        assert!(desktop.contacts.is_contact(&alice.pk()).await.unwrap(), "in the book as on the phone");
        assert!(desktop.dm.presence_allowed(&alice.pk()).await.unwrap(), "her presence is watched and shown here too");
        assert!(desktop.receive(&own_copy(&acc.outbounds)).await.is_empty(), "a replay");

        // Removed on the phone: gone from the desktop's book too.
        bob.clock.0.store(1_000_100, Ordering::SeqCst);
        let rm = bob.dm.act(&bob.keys, &alice.pk(), Action::Remove).await.unwrap();
        let fx = desktop.receive(&own_copy(&rm.outbounds)).await;
        let mut told = names(&fx);
        told.sort();
        assert_eq!(told, vec![UI_EVENT_CONTACTS_UPDATED, UI_EVENT_DM_RELATIONSHIP]);
        assert_eq!(mode(&desktop, &alice).await, mode(&bob, &alice).await, "the devices agree: her old request is not back");
        assert_eq!(mode(&desktop, &alice).await, "mutual_reconnect");
        assert!(!desktop.contacts.is_contact(&alice.pk()).await.unwrap());
        assert!(!desktop.dm.presence_allowed(&alice.pk()).await.unwrap());
    }

    #[tokio::test]
    async fn the_book_is_filled_once_with_whom_i_approved_before() {
        // A device from before the mirror: Bob approved, not in the book.
        let (alice, bob) = mutual().await;
        let carol = gated().await;
        alice.dm.act(&alice.keys, &carol.pk(), Action::Request).await.unwrap();
        alice.dm.act(&alice.keys, &carol.pk(), Action::Block).await.unwrap();
        assert!(!alice.contacts.is_contact(&bob.pk()).await.unwrap());

        assert_eq!(alice.dm.fill_book_once().await.unwrap(), vec![bob.pk()], "the blocked one stays out");
        assert!(alice.contacts.is_contact(&bob.pk()).await.unwrap());
        assert!(!alice.contacts.is_contact(&carol.pk()).await.unwrap());

        // Once: who is taken out of the book later stays out.
        alice.contacts.remove(&bob.pk()).await.unwrap();
        assert!(alice.dm.fill_book_once().await.unwrap().is_empty());
        assert!(!alice.contacts.is_contact(&bob.pk()).await.unwrap());
    }

    #[tokio::test]
    async fn the_fill_leaves_out_whom_i_removed_from_the_book() {
        // Removed from Contacts before the matrix, the chat kept: migration
        // 007 inferred an approval from the chat (no signal of mine behind it).
        let (alice, bob) = mutual().await;
        let carol = gated().await;
        alice.dm.act(&alice.keys, &carol.pk(), Action::Request).await.unwrap();
        alice.contacts.add(&alice.pk(), bob.pk().as_hex(), None).await.unwrap();
        alice.contacts.remove(&bob.pk()).await.unwrap();
        let mut inferred = dm_relations::get(&alice.dm.store, bob.pk().as_hex(), None).await.unwrap().unwrap();
        assert_eq!(inferred.my_contact, "approved");
        inferred.last_my_signal_at = 0;
        dm_relations::put(&alice.dm.store, &inferred).await.unwrap();
        // Carol: removed here, then approved again on my other device.
        alice.contacts.add(&alice.pk(), carol.pk().as_hex(), None).await.unwrap();
        alice.contacts.remove(&carol.pk()).await.unwrap();
        let removed_at = messenger_store::contacts::get(&alice.dm.store, carol.pk().as_hex()).await.unwrap().unwrap().deleted_at.unwrap();
        let mut again = dm_relations::get(&alice.dm.store, carol.pk().as_hex(), None).await.unwrap().unwrap();
        again.last_my_signal_at = removed_at + 60;
        dm_relations::put(&alice.dm.store, &again).await.unwrap();

        assert_eq!(alice.dm.fill_book_once().await.unwrap(), vec![carol.pk()], "only the approval sent after the removal");
        assert!(!alice.contacts.is_contact(&bob.pk()).await.unwrap(), "the removal holds");
        assert!(!alice.dm.presence_allowed(&bob.pk()).await.unwrap(), "and nothing is shared with him");
        assert!(alice.contacts.is_contact(&carol.pk()).await.unwrap());
    }

    // ─── Stage 6: attachments ───────────────────────────────────────────────

    fn media_fields(name: &str) -> serde_json::Value {
        serde_json::json!({ "name": name, "mime": "image/png", "size": 10, "kind": "image" })
    }

    #[tokio::test]
    async fn placeholder_becomes_a_message_and_reaches_the_peer() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), Some(" look "), messenger_core::TextFormat::Plain).await.unwrap();
        assert!(ph.id.starts_with("local:"));
        assert_eq!(ph.status, "uploading");
        assert_eq!(ph.text.as_deref(), Some("look"));
        assert_eq!(ph.media.as_ref().unwrap()["name"], "cat.png");
        assert_eq!(alice.dm.open_chat(&bob.pk()).await.unwrap().last_preview.as_deref(), Some("📎 cat.png"));
        // The list says what it is: a photo with its caption, not the name of its file.
        assert_eq!(
            alice.dm.open_chat(&bob.pk()).await.unwrap().last_body,
            Some(messenger_core::Body::Media { kind: "image".into(), name: "cat.png".into(), caption: Some("look".into()), duration_ms: None, batch: None })
        );

        let envelope = Envelope::new("media").with("name", "cat.png").with("caption", "look").with("key", "k");
        let mut local = media_fields("cat.png");
        local["local_path"] = "/home/a/cat.png".into();
        let p = alice.dm.media_finish(&alice.keys, &ph.id, envelope, local).await.unwrap();
        assert!(alice.dm.message(&ph.id).await.unwrap().is_none(), "placeholder is gone");
        assert_eq!(p.message.content_type, "media");
        assert_eq!(p.message.status, "queued");
        assert_eq!(p.message.media.as_ref().unwrap()["local_path"], "/home/a/cat.png");

        let fx = bob.receive(&peer_event(&p)).await;
        assert!(names(&fx).contains(&"dm.message".to_string()));
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let got = bob.dm.messages(&chat.id, None, 50).await.unwrap().pop().unwrap();
        assert_eq!(got.content_type, "media");
        assert_eq!(got.text.as_deref(), Some("look"), "caption is the text");
        assert_eq!(got.media.as_ref().unwrap()["key"], "k");
        assert!(got.media.as_ref().unwrap().get("local_path").is_none(), "paths never travel");

        bob.dm.media_set_local_path(&got.id, "/cache/cat.png").await.unwrap();
        assert_eq!(bob.dm.message(&got.id).await.unwrap().unwrap().media.unwrap()["local_path"], "/cache/cat.png");
    }

    /// The mark of a file no server holds is this device's: it comes and
    /// goes once, and a file found here takes it away with its path.
    #[tokio::test]
    async fn the_mark_of_a_file_gone_comes_and_goes() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), None, messenger_core::TextFormat::Plain).await.unwrap();
        let envelope = Envelope::new("media").with("kind", "image").with("name", "cat.png").with("key", "k");
        let p = alice.dm.media_finish(&alice.keys, &ph.id, envelope, media_fields("cat.png")).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let id = bob.dm.messages(&chat.id, None, 50).await.unwrap().pop().unwrap().id;
        let media = async || bob.dm.message(&id).await.unwrap().unwrap().media.unwrap();

        assert!(!crate::media::is_gone(&media().await));
        assert!(bob.dm.media_set_gone(&id, true).await.unwrap());
        assert!(!bob.dm.media_set_gone(&id, true).await.unwrap(), "marked already");
        assert!(crate::media::is_gone(&media().await));
        assert_eq!(media().await["key"], "k", "the rest stays");

        bob.dm.media_set_local_path(&id, "/cache/cat.png").await.unwrap();
        let here = media().await;
        assert_eq!(here["local_path"], "/cache/cat.png");
        assert!(here.get("gone").is_none(), "a file here is not gone");
        assert!(!bob.dm.media_set_gone(&id, false).await.unwrap(), "no mark to take away");
        assert!(!bob.dm.media_set_gone("nope", true).await.unwrap(), "no such message");
    }

    #[tokio::test]
    async fn a_local_path_in_a_peers_envelope_is_dropped() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), None, messenger_core::TextFormat::Plain).await.unwrap();
        // A hostile client puts the fields only Bob's device writes into
        // what travels.
        let envelope = Envelope::new("media")
            .with("kind", "image")
            .with("name", "cat.png")
            .with("key", "k")
            .with("local_path", "/home/bob/.ssh/id_ed25519")
            .with("transfer_id", "t1")
            .with("original", true)
            .with("quality", "full")
            .with("uncompressed", true)
            // Would keep Bob's app from fetching the file by itself.
            .with("gone", true);
        let p = alice.dm.media_finish(&alice.keys, &ph.id, envelope, media_fields("cat.png")).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let got = bob.dm.messages(&chat.id, None, 50).await.unwrap().pop().unwrap();
        let media = got.media.unwrap();
        for name in crate::media::LOCAL_FIELDS {
            assert!(media.get(name).is_none(), "{name} is not taken from the wire");
        }
        assert_eq!(media["key"], "k");
        assert_eq!(media["name"], "cat.png");
    }

    #[tokio::test]
    async fn the_caption_of_a_sent_photo_can_be_edited_but_not_while_it_uploads() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), Some("look"), messenger_core::TextFormat::Plain).await.unwrap();
        // The placeholder's id never reaches Bob: an edit of it would be lost.
        assert!(alice.dm.prepare_edit(&alice.keys, &ph.id, "later").await.is_err());

        let envelope = Envelope::new("media").with("kind", "image").with("name", "cat.png").with("caption", "look").with("key", "k");
        let p = alice.dm.media_finish(&alice.keys, &ph.id, envelope, media_fields("cat.png")).await.unwrap();
        bob.receive(&peer_event(&p)).await;

        let e = alice.dm.prepare_edit(&alice.keys, &p.message.id, " a cat ").await.unwrap();
        assert_eq!(e.message.text.as_deref(), Some("a cat"));
        assert_eq!(e.message.content_type, "media");
        assert!(e.message.edited_at.is_some());
        assert_eq!(names(&bob.receive(&peer_event(&e)).await), vec!["dm.updated"]);
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let got = bob.dm.message(&p.message.id).await.unwrap().unwrap();
        assert_eq!(got.text.as_deref(), Some("a cat"));
        assert!(got.edited_at.is_some());
        assert_eq!(got.media.as_ref().unwrap()["key"], "k", "the file stays");
        assert_eq!(chat.last_preview.as_deref(), Some("📎 a cat"));
    }

    #[tokio::test]
    async fn a_quote_of_a_captionless_photo_says_it_is_a_photo_not_deleted() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), None, messenger_core::TextFormat::Plain).await.unwrap();
        // A real small JPEG preview travels with the photo.
        let thumb = "/9j/4AECAw==".to_string(); // FF D8 FF E0 01 02 03
        let envelope = Envelope::new("media").with("kind", "image").with("name", "cat.png").with("key", "k").with("thumb", thumb.as_str());
        let mut local = media_fields("cat.png");
        local["local_path"] = "/home/a/cat.png".into();
        local["thumb"] = thumb.clone().into();
        let p = alice.dm.media_finish(&alice.keys, &ph.id, envelope, local).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        assert!(p.message.text.is_none());

        // Bob quotes it; Alice receives the quote.
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let r = bob.dm.prepare_text(&bob.keys, &alice.pk(), "nice", Some(&p.message.id)).await.unwrap();
        alice.receive(&peer_event(&r)).await;
        let b_chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let a_chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        for quote in [
            r.message.reply_to.clone().unwrap(),
            bob.dm.messages(&b_chat.id, None, 50).await.unwrap().pop().unwrap().reply_to.unwrap(),
            alice.dm.messages(&a_chat.id, None, 50).await.unwrap().pop().unwrap().reply_to.unwrap(),
        ] {
            assert_eq!(quote.id, p.message.id);
            assert!(quote.text.is_none() && !quote.deleted);
            assert_eq!(quote.content_type, "media");
            let media = quote.media.unwrap();
            assert_eq!(media["kind"], "image");
            assert_eq!(media["name"], "cat.png");
            assert!(media.get("local_path").is_none() && media.get("key").is_none(), "only what the quote says");
            assert_eq!(media["thumb"], thumb.as_str(), "the quote shows the picture");
        }
    }

    #[test]
    fn only_a_small_jpeg_preview_goes_into_a_quote() {
        assert!(quotable_thumb("/9j/4AECAw=="));
        assert!(!quotable_thumb("iVBORw0KGgo="), "not a JPEG");
        assert!(!quotable_thumb("/9j/<script>"), "not base64");
        assert!(!quotable_thumb(&format!("/9j/{}", "A".repeat(22_000))), "too big");
    }

    #[tokio::test]
    async fn a_quote_of_a_message_taken_back_is_marked_deleted_and_shows_no_media() {
        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("cat.png"), None, messenger_core::TextFormat::Plain).await.unwrap();
        let p = alice.dm.media_finish(&alice.keys, &ph.id, Envelope::new("media").with("kind", "image").with("name", "cat.png"), media_fields("cat.png")).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        bob.dm.prepare_text(&bob.keys, &alice.pk(), "nice", Some(&p.message.id)).await.unwrap();

        let d = alice.dm.prepare_delete(&alice.keys, &p.message.id).await.unwrap();
        bob.receive(&peer_event(&d)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let quote = bob.dm.messages(&chat.id, None, 50).await.unwrap().pop().unwrap().reply_to.unwrap();
        assert!(quote.deleted && quote.text.is_none() && quote.media.is_none());
    }

    #[test]
    fn an_old_reply_preview_without_the_new_fields_still_reads() {
        let q: ReplyPreview = serde_json::from_str(r#"{"id":"a","sender_pubkey":"b","text":null}"#).unwrap();
        assert!(!q.deleted && q.content_type.is_empty() && q.media.is_none());
    }
    #[tokio::test]
    async fn media_is_refused_as_a_first_message_and_discard_cleans_up() {
        let alice = gated().await;
        let bob = gated().await;
        let err = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("a.png"), None, messenger_core::TextFormat::Plain).await.unwrap_err();
        assert_eq!(reason(err), "dm_first_message_must_be_text");

        let (alice, bob) = mutual().await;
        let ph = alice.dm.media_placeholder(&alice.keys, &bob.pk(), media_fields("a.png"), None, messenger_core::TextFormat::Plain).await.unwrap();
        assert!(alice.dm.media_discard("not-a-placeholder").await.is_ok());
        let real = alice.dm.prepare_text(&alice.keys, &bob.pk(), "text", None).await.unwrap();
        assert!(alice.dm.media_discard(&real.message.id).await.is_err(), "only placeholders can be discarded");
        alice.dm.media_discard(&ph.id).await.unwrap();
        assert!(alice.dm.message(&ph.id).await.unwrap().is_none());
        assert_eq!(alice.dm.open_chat(&bob.pk()).await.unwrap().last_preview.as_deref(), Some("text"));
    }

    // ─── Stage A: receipts ──────────────────────────────────────────────────

    /// A receipt as the runtime builds it: to the peer only, out of sight.
    fn receipt(from: &Party, to: &Party, note: &Envelope) -> WireEvent {
        let now = from.clock.now().secs();
        let w = crate::wrap::wrap_note(&from.keys, to.pk(), &note.encode(), now, false, Some(now + 7 * 86_400)).unwrap();
        assert!(w.to_self.is_none(), "my devices are not told of my receipts");
        w.to_peer
    }

    async fn take_delivered(p: &Party) -> Vec<(String, String, Vec<String>)> {
        p.dm.take_due_delivered(p.clock.now().secs()).await.unwrap()
    }

    #[tokio::test]
    async fn delivered_receipt_paints_the_second_tick() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "did it come?", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;

        let due = take_delivered(&bob).await;
        assert_eq!(due.len(), 1, "one note per peer");
        let (chat_id, peer, ids) = &due[0];
        assert_eq!((chat_id.as_str(), peer.as_str()), (chats::dm_chat_id(alice.pk().as_hex(), None).as_str(), alice.pk().as_hex()));
        assert!(ids.contains(&p.message.id));
        assert!(!ids.iter().any(|id| id.starts_with("sys:")), "system lines are nobody's messages");
        assert!(take_delivered(&bob).await.is_empty(), "taken once");

        let note = receipt(&bob, &alice, &Envelope::receipt_delivered(ids));
        assert!(alice.dm.message(&p.message.id).await.unwrap().unwrap().delivered_at.is_none());
        let fx = alice.receive(&note).await;
        assert!(names(&fx).iter().all(|n| n == "dm.updated") && !fx.is_empty());
        let m = alice.dm.message(&p.message.id).await.unwrap().unwrap();
        assert_eq!(m.delivered_at, Some(bob.clock.now().secs()));
        assert_eq!(m.read_at, None, "delivered is not read");
        assert!(alice.receive(&note).await.is_empty(), "the same receipt again changes nothing");

        // Alice's second device hears of the receipt before its copy of the message.
        let phone = Party::with_keys(alice.keys.clone()).await;
        assert!(phone.receive(&note).await.is_empty());
        phone.receive(&self_event(&p)).await;
        assert!(phone.dm.message(&p.message.id).await.unwrap().unwrap().delivered_at.is_some());

        // Bob's own messages are never marked by a receipt about them.
        let b = bob.dm.prepare_text(&bob.keys, &alice.pk(), "mine", None).await.unwrap();
        alice.receive(&peer_event(&b)).await;
        let forged = receipt(&bob, &alice, &Envelope::receipt_delivered(std::slice::from_ref(&b.message.id)));
        assert!(alice.receive(&forged).await.is_empty());
        assert!(messenger_store::receipts::delivered_at(alice.dm.store(), &b.message.id, bob.pk().as_hex()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_receipt_is_a_watermark() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let m1 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "one", None).await.unwrap();
        let m2 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "two", None).await.unwrap();
        for p in [&m1, &m2] {
            bob.receive(&peer_event(p)).await;
        }
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        bob.dm.mark_read(&chat.id).await.unwrap();
        let m3 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "three, not read yet", None).await.unwrap();

        let due = bob.dm.take_due_read().await.unwrap();
        assert_eq!(due, vec![(chat.id.clone(), m2.message.created_at)]);
        assert!(bob.dm.take_due_read().await.unwrap().is_empty(), "taken once");

        bob.clock.0.store(1_000_200, Ordering::SeqCst);
        let note = receipt(&bob, &alice, &Envelope::receipt_read(m2.message.created_at));
        assert_eq!(names(&alice.receive(&note).await), vec!["chat.receipt"]);
        let a_chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        let list = alice.dm.messages(&a_chat.id, None, 50).await.unwrap();
        let of = |id: &str| list.iter().find(|m| m.id == id).unwrap().clone();
        assert_eq!(of(&m1.message.id).read_at, Some(m2.message.created_at));
        assert_eq!(of(&m2.message.id).read_at, Some(m2.message.created_at));
        assert_eq!(of(&m1.message.id).delivered_at, Some(m2.message.created_at), "read says delivered");
        assert_eq!(of(&m3.message.id).read_at, None);
        assert_eq!(of(&m3.message.id).delivered_at, None);
        assert!(list.iter().filter(|m| m.direction == "in").all(|m| m.read_at.is_none() && m.delivered_at.is_none()));

        // An older mark that comes late moves nothing back; a mark from the
        // future covers what is here, not what I write next.
        let late = receipt(&bob, &alice, &Envelope::receipt_read(m1.message.created_at));
        assert!(alice.receive(&late).await.is_empty());
        let ahead = receipt(&bob, &alice, &Envelope::receipt_read(9_999_999));
        assert_eq!(names(&alice.receive(&ahead).await), vec!["chat.receipt"]);
        assert!(alice.dm.message(&m3.message.id).await.unwrap().unwrap().read_at.is_some());
        alice.clock.0.store(1_000_300, Ordering::SeqCst);
        let m4 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "four", None).await.unwrap();
        assert_eq!(m4.message.read_at, None);
        assert_eq!(alice.dm.message(&m4.message.id).await.unwrap().unwrap().read_at, None);
    }

    #[tokio::test]
    async fn a_read_mark_dated_ahead_covers_nothing_i_write_later() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let m1 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "one", None).await.unwrap();
        bob.receive(&peer_event(&m1)).await;

        // Bob's note says it read everything up to 2286, and is dated 2286 too.
        bob.clock.0.store(9_999_999_999, Ordering::SeqCst);
        let ahead = receipt(&bob, &alice, &Envelope::receipt_read(9_999_999_999));
        assert_eq!(names(&alice.receive(&ahead).await), vec!["chat.receipt"]);
        assert!(alice.dm.message(&m1.message.id).await.unwrap().unwrap().read_at.is_some(), "what is here is read");
        let chat = chats::dm_chat_id(bob.pk().as_hex(), None);
        let marks = messenger_store::receipts::peer_reads(alice.dm.store(), &chat).await.unwrap();
        assert!(marks[0].1 <= 1_000_100, "no further than my clock: {marks:?}");

        alice.clock.0.store(1_000_300, Ordering::SeqCst);
        let m2 = alice.dm.prepare_text(&alice.keys, &bob.pk(), "two", None).await.unwrap();
        let shown = alice.dm.message(&m2.message.id).await.unwrap().unwrap();
        assert_eq!((shown.read_at, shown.delivered_at), (None, None), "written after the note: not read");
    }

    #[tokio::test]
    async fn a_receipt_before_my_device_knows_the_peer_still_counts() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let p = alice.dm.prepare_text(&alice.keys, &bob.pk(), "did it come?", None).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        let (_, _, ids) = take_delivered(&bob).await.remove(0);
        bob.clock.0.store(1_000_200, Ordering::SeqCst);
        let delivered = receipt(&bob, &alice, &Envelope::receipt_delivered(&ids));
        let read = receipt(&bob, &alice, &Envelope::receipt_read(p.message.created_at));

        // Alice logs in on a new phone, gate on as in the app. History comes
        // in any order: Bob's notes before the accept and before Alice's own
        // copy of the message they name.
        let phone = gated_with(alice.keys.clone()).await;
        phone.clock.0.store(1_000_300, Ordering::SeqCst);
        assert_eq!(mode(&phone, &bob).await, "first_contact");
        assert!(phone.receive(&delivered).await.is_empty());
        assert!(phone.receive(&read).await.is_empty(), "nothing to repaint yet");
        assert!(phone.dm.list_chats(true).await.unwrap().is_empty(), "a note makes no chat");
        phone.receive(&self_event(&p)).await;
        let m = phone.dm.message(&p.message.id).await.unwrap().unwrap();
        assert_eq!(m.delivered_at, Some(1_000_200));
        assert_eq!(m.read_at, Some(p.message.created_at));
    }

    #[tokio::test]
    async fn read_receipts_obey_the_toggle_both_ways() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap();
        bob.receive(&peer_event(&m)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();

        // Bob turned them off: what he reads is not told, and turning them on
        // again does not tell it later.
        settings::set_bool(bob.dm.store(), crate::notes::KEY_READ_RECEIPTS, false).await.unwrap();
        bob.dm.mark_read(&chat.id).await.unwrap();
        assert!(bob.dm.take_due_read().await.unwrap().is_empty());
        settings::set_bool(bob.dm.store(), crate::notes::KEY_READ_RECEIPTS, true).await.unwrap();
        assert!(bob.dm.take_due_read().await.unwrap().is_empty());
        assert_eq!(take_delivered(&bob).await.len(), 1, "delivery is told whatever the toggle says");

        // Alice turned them off: what Bob tells is not kept, and no one is
        // shown to have read anything; delivered stays.
        let note = receipt(&bob, &alice, &Envelope::receipt_read(m.message.created_at));
        settings::set_bool(alice.dm.store(), crate::notes::KEY_READ_RECEIPTS, false).await.unwrap();
        assert!(alice.receive(&note).await.is_empty());
        assert!(alice.dm.message(&m.message.id).await.unwrap().unwrap().read_at.is_none());
        settings::set_bool(alice.dm.store(), crate::notes::KEY_READ_RECEIPTS, true).await.unwrap();
        let again = receipt(&bob, &alice, &Envelope::receipt_read(m.message.created_at));
        assert_eq!(names(&alice.receive(&again).await), vec!["chat.receipt"]);
        settings::set_bool(alice.dm.store(), crate::notes::KEY_READ_RECEIPTS, false).await.unwrap();
        let shown = alice.dm.message(&m.message.id).await.unwrap().unwrap();
        assert_eq!((shown.read_at, shown.delivered_at), (None, Some(m.message.created_at)), "the mark is kept, not shown");
        settings::set_bool(alice.dm.store(), crate::notes::KEY_READ_RECEIPTS, true).await.unwrap();
        assert_eq!(alice.dm.message(&m.message.id).await.unwrap().unwrap().read_at, Some(m.message.created_at));
    }

    #[tokio::test]
    async fn stale_history_is_acked_silently() {
        let alice = Party::new().await;
        let mut bob = Party::new().await;
        bob.session_started_at = 1_000_000;
        let now = bob.clock.now().secs();
        let old = wrap(&alice.keys, bob.pk(), &Envelope::text("last month").encode(), now - 8 * 86_400, None).unwrap();
        let recent = wrap(&alice.keys, bob.pk(), &Envelope::text("yesterday").encode(), now - 86_400, None).unwrap();
        bob.receive_from(&old.to_peer, true).await;
        bob.receive_from(&recent.to_peer, true).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let ids: Vec<String> = bob.dm.messages(&chat.id, None, 50).await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids.len(), 2);

        // Acknowledged on arrival: not owed even to a take that looks further back.
        let owed = messenger_store::receipts::take_due_delivered(bob.dm.store(), now, 0).await.unwrap();
        assert_eq!(owed, vec![(chat.id.clone(), vec![ids[1].clone()])], "only the recent one");
    }

    #[tokio::test]
    async fn a_strangers_note_shows_nothing_and_a_blocked_ones_is_dropped() {
        let alice = gated().await;
        let bob = gated().await;
        let id = "ab".repeat(32);
        for note in [Envelope::receipt_delivered(std::slice::from_ref(&id)), Envelope::receipt_read(1_000_000)] {
            assert!(alice.receive(&receipt(&bob, &alice, &note)).await.is_empty(), "nothing to repaint");
        }
        assert!(alice.dm.list_chats(true).await.unwrap().is_empty(), "a note makes no chat");

        // Nor are receipts owed to someone whose request I have not accepted,
        // and what he said marks none of his own messages.
        let p = bob.dm.prepare_text(&bob.keys, &alice.pk(), "may I?", None).await.unwrap();
        alice.receive(&peer_event(&p)).await;
        assert!(take_delivered(&alice).await.is_empty());
        let chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        let list = alice.dm.messages(&chat.id, None, 50).await.unwrap();
        assert!(list.iter().all(|m| m.delivered_at.is_none() && m.read_at.is_none()));

        // Blocked: the notes of a former friend are dropped.
        let (carol, dave) = mutual().await;
        carol.dm.act(&carol.keys, &dave.pk(), Action::Block).await.unwrap();
        for note in [Envelope::receipt_delivered(std::slice::from_ref(&id)), Envelope::receipt_read(1_000_000)] {
            assert!(carol.receive(&receipt(&dave, &carol, &note)).await.is_empty());
        }
        let store = carol.dm.store();
        assert!(messenger_store::receipts::delivered_at(store, &id, dave.pk().as_hex()).await.unwrap().is_none());
        assert!(messenger_store::receipts::peer_reads(store, &chats::dm_chat_id(dave.pk().as_hex(), None)).await.unwrap().is_empty());
    }

    // ─── Stage B: reactions ─────────────────────────────────────────────────

    use crate::reactions::PreparedReaction;
    use crate::view::ReactionView;

    /// A device that knows whose it is, so that it can tell its own reactions.
    async fn signed(keys: Keys) -> Party {
        let p = Party::with_keys(keys).await;
        p.dm.set_signer(Some(p.keys.clone()));
        p
    }

    fn reaction_to_peer(r: &PreparedReaction) -> WireEvent {
        match &r.to_peer {
            Outbound::PublishToInbox { event, .. } => event.clone(),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn reaction_to_self(r: &PreparedReaction) -> WireEvent {
        match r.to_self.as_ref().expect("a copy for my devices") {
            Outbound::PublishOwn { event } => event.clone(),
            other => panic!("unexpected {other:?}"),
        }
    }

    /// A reaction note as another client could write it, unchecked.
    fn reaction_note(from: &Party, to: &Party, target: &str, emoji: &str, set: bool) -> WireEvent {
        let now = from.clock.now().secs();
        crate::wrap::wrap_note(&from.keys, to.pk(), &Envelope::reaction(target, emoji, set).encode(), now, false, None).unwrap().to_peer
    }

    async fn shown(p: &Party, id: &str) -> Vec<ReactionView> {
        p.dm.message(id).await.unwrap().expect("the message is here").reactions
    }

    fn view(emoji: &str, count: i64, mine: bool) -> ReactionView {
        ReactionView { emoji: emoji.into(), count, mine }
    }

    #[tokio::test]
    async fn reactions_toggle_and_reach_the_other_device() {
        let alice = signed(Keys::generate()).await;
        let phone = signed(alice.keys.clone()).await;
        let bob = signed(Keys::generate()).await;
        let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "lunch?", None).await.unwrap();
        alice.receive(&peer_event(&m)).await;
        phone.receive(&peer_event(&m)).await;
        bob.receive(&self_event(&m)).await;

        let r = alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap();
        assert_eq!(r.chat_id, chats::dm_chat_id(bob.pk().as_hex(), None));
        assert_eq!(r.message.reactions, vec![view("👍", 1, true)]);
        assert_eq!(names(&bob.receive(&reaction_to_peer(&r)).await), vec!["dm.updated"]);
        assert_eq!(shown(&bob, &m.message.id).await, vec![view("👍", 1, false)]);
        assert!(bob.receive(&reaction_to_peer(&r)).await.is_empty(), "the same note again changes nothing");
        assert_eq!(names(&phone.receive(&reaction_to_self(&r)).await), vec!["dm.updated"]);
        assert_eq!(shown(&phone, &m.message.id).await, vec![view("👍", 1, true)], "my copy says it is mine");
        assert!(alice.receive(&reaction_to_self(&r)).await.is_empty(), "my own echo changes nothing");

        // Bob joins with the same emoji; his list reads two.
        let b = bob.dm.prepare_reaction(&bob.keys, &m.message.id, "👍").await.unwrap();
        assert_eq!(b.message.reactions, vec![view("👍", 2, true)]);
        alice.receive(&reaction_to_peer(&b)).await;
        phone.receive(&reaction_to_peer(&b)).await;
        assert_eq!(shown(&alice, &m.message.id).await, vec![view("👍", 2, true)]);

        // A second tap in the same second takes it back, everywhere.
        let off = alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap();
        assert_eq!(off.message.reactions, vec![view("👍", 1, false)]);
        assert_eq!(Envelope::parse(&opened_content(&bob, &reaction_to_peer(&off))).unwrap(), Envelope::reaction(&m.message.id, "👍", false));
        assert_eq!(names(&bob.receive(&reaction_to_peer(&off)).await), vec!["dm.updated"]);
        assert_eq!(names(&phone.receive(&reaction_to_self(&off)).await), vec!["dm.updated"]);
        for p in [&bob, &phone] {
            assert_eq!(shown(p, &m.message.id).await, vec![view("👍", 1, p.pk() == bob.pk())]);
        }
        // The put coming late does not bring it back.
        assert!(phone.receive(&reaction_to_self(&r)).await.is_empty());
        assert_eq!(shown(&phone, &m.message.id).await, vec![view("👍", 1, false)]);

        // Counted where it was made, and nowhere else.
        assert_eq!(alice.dm.emoji_top(6).await.unwrap(), vec!["👍"]);
        assert!(phone.dm.emoji_top(6).await.unwrap().is_empty(), "the map tells the phone, not the reaction");
    }

    fn opened_content(to: &Party, event: &WireEvent) -> String {
        let ev: Event = serde_json::from_value(event.json.clone()).unwrap();
        let u = UnwrappedGift::from_gift_wrap(&to.keys, &ev).unwrap();
        assert_eq!(u.rumor.kind.as_u16(), KIND_PEER_NOTE_RUMOR);
        u.rumor.content
    }

    #[tokio::test]
    async fn a_fourth_emoji_is_refused_here_and_not_shown_there() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "news", None).await.unwrap();
        alice.receive(&peer_event(&m)).await;
        bob.receive(&self_event(&m)).await;
        let id = m.message.id.clone();

        for e in ["👍", "❤️", "😂"] {
            alice.clock.0.fetch_add(1, Ordering::SeqCst);
            let r = alice.dm.prepare_reaction(&alice.keys, &id, e).await.unwrap();
            bob.receive(&reaction_to_peer(&r)).await;
        }
        assert_eq!(reason(alice.dm.prepare_reaction(&alice.keys, &id, "🔥").await.unwrap_err()), "reaction_limit");
        assert_eq!(reason(alice.dm.prepare_reaction(&alice.keys, &id, "ok").await.unwrap_err()), "reaction_invalid");
        // Three different stand on it: Bob may join one of them, not bring a fourth.
        assert_eq!(reason(bob.dm.prepare_reaction(&bob.keys, &id, "🔥").await.unwrap_err()), "reaction_limit");
        bob.clock.0.store(1_000_010, Ordering::SeqCst);
        let joined = bob.dm.prepare_reaction(&bob.keys, &id, "❤️").await.unwrap();
        assert_eq!(joined.message.reactions, vec![view("👍", 1, false), view("❤️", 2, true), view("😂", 1, false)]);

        // A client that does not keep the rules: a fourth of hers is kept
        // but not shown, while three earlier ones stand; what is no
        // reaction at all is dropped without a word.
        alice.clock.0.fetch_add(1, Ordering::SeqCst);
        bob.receive(&reaction_note(&alice, &bob, &id, "🔥", true)).await;
        assert!(bob.receive(&reaction_note(&alice, &bob, &id, "hello", true)).await.is_empty());
        assert!(bob.receive(&reaction_note(&alice, &bob, "not-an-id", "🔥", true)).await.is_empty());
        let on_bob = shown(&bob, &id).await;
        assert_eq!(on_bob.iter().map(|r| r.emoji.as_str()).collect::<Vec<_>>(), vec!["👍", "❤️", "😂"]);

        // Taking one back frees a place.
        let off = alice.dm.prepare_reaction(&alice.keys, &id, "😂").await.unwrap();
        bob.receive(&reaction_to_peer(&off)).await;
        let fire = alice.dm.prepare_reaction(&alice.keys, &id, "🔥").await.unwrap();
        bob.receive(&reaction_to_peer(&fire)).await;
        assert_eq!(shown(&bob, &id).await, vec![view("👍", 1, false), view("❤️", 2, true), view("🔥", 1, false)]);
    }

    /// Bob has three on a message, takes one back and puts another; Alice
    /// and his own phone hear the two notes in either order and agree.
    #[tokio::test]
    async fn what_an_author_shows_does_not_depend_on_the_order_notes_come_in() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let phone = signed(bob.keys.clone()).await;
        let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "plans?", None).await.unwrap();
        for p in [&bob, &phone] {
            p.receive(&peer_event(&m)).await;
        }
        alice.receive(&self_event(&m)).await;
        let id = m.message.id.clone();
        let mut notes = Vec::new();
        for e in ["👍", "❤️", "😂", "😂", "🔥"] {
            bob.clock.0.fetch_add(1, Ordering::SeqCst);
            notes.push(bob.dm.prepare_reaction(&bob.keys, &id, e).await.unwrap());
        }
        let want = vec![view("👍", 1, true), view("❤️", 1, true), view("🔥", 1, true)];
        assert_eq!(shown(&bob, &id).await, want);

        // Alice: the 🔥 before the take-back of 😂.
        for i in [0, 1, 2, 4, 3] {
            alice.receive(&reaction_to_peer(&notes[i])).await;
        }
        // The phone: in the order they were made.
        for r in &notes {
            phone.receive(&reaction_to_self(r)).await;
        }
        assert_eq!(shown(&phone, &id).await, want);
        let on_alice: Vec<_> = want.iter().map(|r| view(&r.emoji, 1, false)).collect();
        assert_eq!(shown(&alice, &id).await, on_alice);
    }

    /// A stranger's notes name ids that never come: a week later they are
    /// gone. What stands on a message that is here stays.
    #[tokio::test]
    async fn reactions_to_nothing_here_are_swept_after_a_week() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let stranger = signed(Keys::generate()).await;
        let m = bob.dm.prepare_text(&bob.keys, &alice.pk(), "hi", None).await.unwrap();
        alice.receive(&peer_event(&m)).await;
        bob.receive(&self_event(&m)).await;
        let r = bob.dm.prepare_reaction(&bob.keys, &m.message.id, "👋").await.unwrap();
        alice.receive(&reaction_to_peer(&r)).await;
        let nowhere = "cd".repeat(32);
        assert!(alice.receive(&reaction_note(&stranger, &alice, &nowhere, "👍", true)).await.is_empty());
        let in_strangers_chat = chats::dm_chat_id(stranger.pk().as_hex(), None);
        let store = alice.dm.store();
        assert!(messenger_store::reactions::get(store, &nowhere, stranger.pk().as_hex(), "👍").await.unwrap().is_some());

        let now = alice.clock.now().secs();
        assert_eq!(alice.dm.prune_reactions_if_due(now).await.unwrap(), 0, "it may still come");
        let later = now + crate::reactions::ORPHAN_KEEP_SECS + 1;
        assert_eq!(alice.dm.prune_reactions_if_due(later).await.unwrap(), 1);
        assert!(messenger_store::reactions::get(store, &nowhere, stranger.pk().as_hex(), "👍").await.unwrap().is_none());
        assert!(alice.dm.messages(&in_strangers_chat, None, 10).await.unwrap().is_empty());
        assert_eq!(shown(&alice, &m.message.id).await, vec![view("👋", 1, false)]);

        // Once a day at most.
        alice.receive(&reaction_note(&stranger, &alice, &nowhere, "🔥", true)).await;
        assert_eq!(alice.dm.prune_reactions_if_due(later + 3600).await.unwrap(), 0);
        assert_eq!(alice.dm.prune_reactions_if_due(later + crate::reactions::PRUNE_EVERY_SECS).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_reaction_before_its_message_waits_by_id() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "see you", None).await.unwrap();
        bob.receive(&peer_event(&m)).await;
        let r = bob.dm.prepare_reaction(&bob.keys, &m.message.id, "🔥").await.unwrap();

        // Alice's new phone hears the reaction before its copy of the message.
        let phone = signed(alice.keys.clone()).await;
        assert!(phone.receive(&reaction_to_peer(&r)).await.is_empty(), "nothing to repaint yet");
        assert!(phone.dm.list_chats(true).await.unwrap().is_empty(), "a reaction makes no chat");
        phone.receive(&self_event(&m)).await;
        assert_eq!(shown(&phone, &m.message.id).await, vec![view("🔥", 1, false)]);
    }

    #[tokio::test]
    async fn a_reaction_names_a_message_of_another_chat_and_shows_nowhere() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let carol = signed(Keys::generate()).await;
        let from_carol = carol.dm.prepare_text(&carol.keys, &alice.pk(), "a secret", None).await.unwrap();
        alice.receive(&peer_event(&from_carol)).await;
        let from_bob = bob.dm.prepare_text(&bob.keys, &alice.pk(), "hi", None).await.unwrap();
        alice.receive(&peer_event(&from_bob)).await;

        // Bob somehow knows the id of Carol's message.
        assert!(alice.receive(&reaction_note(&bob, &alice, &from_carol.message.id, "💩", true)).await.is_empty());
        assert!(shown(&alice, &from_carol.message.id).await.is_empty());
        let in_bobs_chat = alice.dm.messages(&chats::dm_chat_id(bob.pk().as_hex(), None), None, 50).await.unwrap();
        assert!(in_bobs_chat.iter().all(|m| m.reactions.is_empty()));
    }

    #[tokio::test]
    async fn a_blocked_peers_reaction_is_dropped() {
        let (alice, bob) = mutual().await;
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "hello", None).await.unwrap();
        bob.receive(&peer_event(&m)).await;
        alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();

        // Bob does not know yet; what he sends is dropped all the same.
        let r = bob.dm.prepare_reaction(&bob.keys, &m.message.id, "👎").await.unwrap();
        assert!(alice.receive(&reaction_to_peer(&r)).await.is_empty());
        assert!(shown(&alice, &m.message.id).await.is_empty());
        assert!(messenger_store::reactions::active(alice.dm.store(), &m.message.id, &chats::dm_chat_id(bob.pk().as_hex(), None))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(reason(alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap_err()), "dm_blocked");

        // Nor does one go to someone I have not agreed to talk with.
        let stranger = gated().await;
        let ask = stranger.dm.prepare_text(&stranger.keys, &alice.pk(), "may I?", None).await.unwrap();
        alice.receive(&peer_event(&ask)).await;
        let refused = reason(alice.dm.prepare_reaction(&alice.keys, &ask.message.id, "👍").await.unwrap_err());
        assert!(refused.starts_with("dm_"), "{refused}");
        assert!(shown(&alice, &ask.message.id).await.is_empty());
    }

    #[tokio::test]
    async fn a_deleted_message_shows_no_reactions_and_takes_none() {
        let alice = signed(Keys::generate()).await;
        let bob = signed(Keys::generate()).await;
        let m = alice.dm.prepare_text(&alice.keys, &bob.pk(), "oops", None).await.unwrap();
        bob.receive(&peer_event(&m)).await;
        let r = bob.dm.prepare_reaction(&bob.keys, &m.message.id, "😮").await.unwrap();
        alice.receive(&reaction_to_peer(&r)).await;
        assert_eq!(shown(&alice, &m.message.id).await, vec![view("😮", 1, false)]);
        let d = alice.dm.prepare_delete(&alice.keys, &m.message.id).await.unwrap();
        assert!(d.message.reactions.is_empty());
        assert_eq!(reason(alice.dm.prepare_reaction(&alice.keys, &m.message.id, "👍").await.unwrap_err()), "message is deleted");
    }

    #[tokio::test]
    async fn emoji_usage_snapshot_merges_on_my_other_device() {
        let alice = signed(Keys::generate()).await;
        let phone = signed(alice.keys.clone()).await;
        let now = alice.clock.now().secs();
        for e in ["❤️", "👍", "❤️"] {
            alice.dm.emoji_used(e, now).await.unwrap();
        }
        assert_eq!(reason(alice.dm.emoji_used("abc", now).await.unwrap_err()), "reaction_invalid");
        phone.dm.emoji_used("🔥", now - 100).await.unwrap();

        let note = alice.dm.emoji_snapshot_if_due(now).await.unwrap().expect("uses were counted");
        // Three uses in one second keep their order: now, now + 1, now + 2.
        assert_eq!(note, Envelope::own_emoji(&[("❤️".into(), 2, now + 2), ("👍".into(), 1, now + 1)]));
        assert!(alice.dm.emoji_snapshot_if_due(now).await.unwrap().is_none(), "nothing new");
        alice.dm.emoji_used("👍", now + 1).await.unwrap();
        assert!(alice.dm.emoji_snapshot_if_due(now + 599).await.unwrap().is_none(), "not twice in ten minutes");
        let later = alice.dm.emoji_snapshot_if_due(now + 600).await.unwrap().expect("due now");
        assert!(alice.dm.emoji_snapshot_now(now + 601).await.unwrap().is_none(), "taken");

        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &note, now)).await), vec!["emoji.updated"]);
        assert_eq!(phone.dm.emoji_top(6).await.unwrap(), vec!["❤️", "👍", "🔥"]);
        assert!(phone.receive(&own_note(&alice.keys, &note, now)).await.is_empty(), "the same map again");
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &later, now + 600)).await), vec!["emoji.updated"]);
        assert_eq!(phone.dm.emoji_top(2).await.unwrap(), vec!["👍", "❤️"], "the used last first");
        // A map older than what the phone knows takes nothing away.
        assert!(phone.receive(&own_note(&alice.keys, &note, now + 700)).await.is_empty());
        assert_eq!(phone.dm.emoji_top(6).await.unwrap(), vec!["👍", "❤️", "🔥"]);

        // What is not an emoji, or not a pair of numbers, is skipped.
        let junk = Envelope::new(messenger_core::envelope::T_OWN_EMOJI)
            .with("usage", serde_json::json!({ "ok": [9, 1], "😂": "x", "😮": [1], "🎉": [50, now] }));
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &junk, now)).await), vec!["emoji.updated"]);
        // 🎉 is the most used, but the first line is of the used last.
        assert_eq!(phone.dm.emoji_top(6).await.unwrap(), vec!["👍", "❤️", "🎉", "🔥"]);
        // The phone still owes the others its own 🔥: a map it heard does not
        // settle that.
        assert!(phone.dm.emoji_snapshot_if_due(now).await.unwrap().is_some(), "the phone's own 🔥");
        assert!(phone.dm.emoji_snapshot_if_due(now + 10_000).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_map_of_emoji_fits_its_size() {
        let alice = signed(Keys::generate()).await;
        // 64 long emoji weigh more than a map may: the least used fall off.
        let family = "👨\u{200d}👩\u{200d}👧";
        let base = 0x1f600u32;
        for i in 0..80u32 {
            let e = format!("{family}{}", char::from_u32(base + i).unwrap());
            alice.dm.emoji_used(&e, 1_000 + i as i64).await.unwrap();
        }
        let note = alice.dm.emoji_snapshot_now(2_000).await.unwrap().unwrap();
        assert!(note.encode().len() <= crate::own::EMOJI_SNAPSHOT_MAX_BYTES, "{}", note.encode().len());
        let kept = note.fields["usage"].as_object().unwrap().len();
        assert!(kept > 0 && kept < 64, "{kept}");
    }

    // ─── Stage C: presence keys ─────────────────────────────────────────────

    /// The note `from` tells its presence key with, as the runtime builds it.
    fn presence_key_note(from: &Party, key: &Keys, since: i64) -> Envelope {
        let pubkey = key.public_key().to_hex();
        Envelope::presence_key(Some((&pubkey, &crate::notes::presence_proof(key, &from.pk(), since))), since)
    }

    async fn key_of(p: &Party, peer: &Party) -> Option<(String, i64)> {
        messenger_store::presence::key_of(p.dm.store(), peer.pk().as_hex()).await.unwrap()
    }

    fn hex_of(k: &Keys) -> String {
        k.public_key().to_hex()
    }

    /// A note of the module `cloud` from a contact tells the module the
    /// wrap it came in (R2 of task 5б): the trusted device keeps it beside
    /// the share. Without it every share read as classical.
    #[tokio::test]
    async fn a_note_of_the_module_cloud_tells_the_wrap_it_came_in() {
        let (alice, bob) = mutual().await;
        alice.contacts.add(&alice.pk(), bob.pk().as_hex(), None).await.unwrap();
        let share = Envelope::new("recovery.share").with("share", "AQID");
        for hybrid in [true, false] {
            let fx = alice.receive_wrapped(&receipt(&bob, &alice, &share), "wss://r.example", false, hybrid).await;
            let payloads: Vec<&serde_json::Value> = fx
                .iter()
                .filter_map(|e| match e {
                    Effect::Emit(u) if u.name == crate::notes::UI_EVENT_CLOUD_NOTE => Some(&u.payload),
                    _ => None,
                })
                .collect();
            assert_eq!(payloads.len(), 1, "{fx:?}");
            assert_eq!(payloads[0]["t"], "recovery.share");
            assert_eq!(payloads[0]["hybrid"], serde_json::Value::Bool(hybrid), "{}", payloads[0]);
        }
    }

    #[tokio::test]
    async fn a_presence_key_is_taken_with_its_proof_from_anyone_not_blocked() {
        let (alice, bob) = mutual().await;
        let now = alice.clock.now().secs();
        let k1 = Keys::generate();

        // Bob is not in Alice's book (yet): his key is kept, for when he is.
        let fx = alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &k1, 5))).await;
        assert_eq!(names(&fx), vec![crate::notes::UI_EVENT_PRESENCE_KEYS_CHANGED]);
        let Effect::Emit(ui) = &fx[0] else { unreachable!() };
        assert_eq!(ui.payload, serde_json::json!({ "peer": bob.pk().as_hex() }));
        assert_eq!(key_of(&alice, &bob).await, Some((hex_of(&k1), 5)));
        assert!(!alice.dm.presence_allowed(&bob.pk()).await.unwrap(), "not watched nor shown");
        alice.contacts.add(&alice.pk(), bob.pk().as_hex(), None).await.unwrap();
        assert!(alice.dm.presence_allowed(&bob.pk()).await.unwrap());
        assert!(alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &k1, 5))).await.is_empty(), "a replay");

        // An older epoch told late loses; a `since` past the note counts as a second past it.
        assert!(alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &Keys::generate(), 4))).await.is_empty());
        let k2 = Keys::generate();
        assert_eq!(names(&alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &k2, now + 3_600))).await).len(), 1);
        assert_eq!(key_of(&alice, &bob).await, Some((hex_of(&k2), now + 1)));

        // What is not a key, or not proven to be Bob's, is dropped.
        let k3 = Keys::generate();
        let t = messenger_core::envelope::T_PRESENCE_KEY;
        let proof = |owner: &PubKey, since| crate::notes::presence_proof(&k3, owner, since);
        let since = now + 2;
        let mut bad: Vec<Envelope> = [
            serde_json::json!("ff".repeat(32)),
            serde_json::json!(hex_of(&k3).to_uppercase()),
            serde_json::json!(&hex_of(&k3)[..63]),
            serde_json::json!(42),
        ]
        .into_iter()
        .map(|key| Envelope::new(t).with("pubkey", key).with("proof", proof(&bob.pk(), since)).with("since", since))
        .collect();
        bad.push(Envelope::new(t).with("pubkey", hex_of(&k3)).with("since", since));
        bad.push(Envelope::presence_key(Some((&hex_of(&k3), &proof(&alice.pk(), since))), since));
        bad.push(Envelope::presence_key(Some((&hex_of(&k3), &proof(&bob.pk(), since + 1))), since));
        bad.push(Envelope::presence_key(Some((&hex_of(&k3), &"00".repeat(64))), since));
        bad.push(Envelope::presence_key(Some((&hex_of(&k3), "cd")), since));
        bad.push(Envelope::new(t).with("pubkey", hex_of(&k3)).with("proof", proof(&bob.pk(), since)));
        bad.push(Envelope::new(t).with("pubkey", serde_json::Value::Null));
        for note in &bad {
            assert!(alice.receive(&receipt(&bob, &alice, note)).await.is_empty(), "{}", note.encode());
        }
        assert_eq!(key_of(&alice, &bob).await, Some((hex_of(&k2), now + 1)));

        // A contact I only asked: kept, not shown until we both chose to talk.
        let dave = gated().await;
        let ask = alice.dm.prepare_text(&alice.keys, &dave.pk(), "hi dave", None).await.unwrap();
        dave.receive(&peer_event(&ask)).await;
        alice.contacts.add(&alice.pk(), dave.pk().as_hex(), None).await.unwrap();
        assert_eq!(mode(&alice, &dave).await, "request_sent");
        let kd = Keys::generate();
        assert_eq!(names(&alice.receive(&receipt(&dave, &alice, &presence_key_note(&dave, &kd, 1))).await).len(), 1);
        assert_eq!(key_of(&alice, &dave).await, Some((hex_of(&kd), 1)));
        assert!(!alice.dm.presence_allowed(&dave.pk()).await.unwrap());

        // Somebody I blocked: dropped.
        let carol = gated().await;
        alice.dm.act(&alice.keys, &carol.pk(), Action::Block).await.unwrap();
        assert!(alice.receive(&receipt(&carol, &alice, &presence_key_note(&carol, &Keys::generate(), 1))).await.is_empty());
        assert_eq!(key_of(&alice, &carol).await, None);

        // Bob stopped sharing: the key goes, and a key of his told before it
        // and heard after it stays out.
        let fx = alice.receive(&receipt(&bob, &alice, &Envelope::presence_key(None, now + 1))).await;
        assert_eq!(names(&fx), vec![crate::notes::UI_EVENT_PRESENCE_KEYS_CHANGED]);
        assert_eq!(key_of(&alice, &bob).await, None);
        assert!(alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &k1, 5))).await.is_empty());
        assert!(alice.receive(&receipt(&bob, &alice, &presence_key_note(&bob, &k2, now + 1))).await.is_empty());
        assert_eq!(key_of(&alice, &bob).await, None);
    }

    #[tokio::test]
    async fn a_presence_key_of_another_contact_is_not_taken() {
        let (alice, bob) = mutual().await;
        let carol = gated_with(Keys::generate()).await;
        // Carol becomes a contact Alice talks with too.
        let p = carol.dm.prepare_text(&carol.keys, &alice.pk(), "hi", None).await.unwrap();
        alice.receive(&peer_event(&p)).await;
        for w in for_peer(&p.followups) {
            alice.receive(&w).await;
        }
        let acc = alice.dm.act(&alice.keys, &carol.pk(), Action::Accept).await.unwrap();
        for w in for_peer(&acc.outbounds) {
            for back in for_peer(&sends(&carol.receive(&w).await)) {
                alice.receive(&back).await;
            }
        }
        assert_eq!(mode(&alice, &carol).await, "full_chat");
        for peer in [&bob, &carol] {
            alice.contacts.add(&alice.pk(), peer.pk().as_hex(), None).await.unwrap();
        }
        // Bob told Carol his key; she tells it to Alice first, with Bob's proof.
        let k = Keys::generate();
        let bobs_note = presence_key_note(&bob, &k, 1);
        assert!(alice.receive(&receipt(&carol, &alice, &bobs_note)).await.is_empty(), "the proof names Bob");
        assert_eq!(key_of(&alice, &carol).await, None);
        assert_eq!(names(&alice.receive(&receipt(&bob, &alice, &bobs_note)).await).len(), 1);
        assert_eq!(key_of(&alice, &bob).await, Some((hex_of(&k), 1)));
        // Even with the secret of the key, a key Bob holds is not Carol's.
        assert!(alice.receive(&receipt(&carol, &alice, &presence_key_note(&carol, &k, 2))).await.is_empty());
        assert_eq!(key_of(&alice, &carol).await, None);
        assert_eq!(key_of(&alice, &bob).await, Some((hex_of(&k), 1)));
    }

    #[test]
    fn the_proof_of_a_presence_key_is_fixed() {
        // SHA-256 of "veydan-presence-key-v1", 32 bytes 01, and since 1759700000 as i64 LE.
        let owner = PubKey::parse(&"01".repeat(32)).unwrap();
        let digest = crate::notes::presence_proof_digest(&owner, 1_759_700_000);
        assert_eq!(hex::encode(digest), "eb949e1e5c60c048a2e78d382252be61a4a6aa698c125a2cada28824b101ed7b");
        let k = Keys::generate();
        let proof = crate::notes::presence_proof(&k, &owner, 1_759_700_000);
        assert_eq!(proof.len(), 128);
        assert!(crate::notes::presence_proof_ok(&hex_of(&k), &owner, 1_759_700_000, &proof));
        assert!(!crate::notes::presence_proof_ok(&hex_of(&k), &owner, 1_759_700_001, &proof));
        assert!(!crate::notes::presence_proof_ok(&hex_of(&Keys::generate()), &owner, 1_759_700_000, &proof));
    }

    #[tokio::test]
    async fn own_presence_carries_the_epoch_its_since_and_the_switch() {
        use crate::own::PresenceState;
        let alice = Party::new().await;
        let phone = Party::with_keys(alice.keys.clone()).await;
        let now = phone.clock.now().secs();
        let state = |epoch, since, sharing| PresenceState { epoch, since, sharing };
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(0, 0, true));
        // The phone told Bob the key of epoch 0.
        let bob = "bb".repeat(32);
        messenger_store::presence::mark_told(phone.dm.store(), &bob, 0).await.unwrap();

        let fx = phone.receive(&own_note(&alice.keys, &Envelope::own_presence(2, 1_000, true), now)).await;
        assert_eq!(names(&fx), vec![crate::own::UI_EVENT_PRESENCE_EPOCH_CHANGED]);
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(2, 1_000, true), "the since of the device that rotated");
        assert_eq!(
            messenger_store::presence::told(phone.dm.store(), &bob).await.unwrap(),
            Some(2),
            "the device that rotated tells the new key"
        );
        assert_eq!(phone.dm.presence_devices_owed().await.unwrap(), None, "my devices know: one of them told me");

        // Older epochs, the same note again, and what is not a note change nothing.
        for note in [Envelope::own_presence(1, 2_000, false), Envelope::own_presence(2, 1_000, true)] {
            assert!(phone.receive(&own_note(&alice.keys, &note, now + 5)).await.is_empty());
        }
        let t = messenger_core::envelope::T_OWN_PRESENCE;
        for junk in [
            Envelope::new(t).with("epoch", u64::from(u32::MAX) + 1).with("since", 5),
            Envelope::new(t).with("epoch", -3).with("since", 5),
            Envelope::new(t).with("epoch", 9),
            Envelope::new(t).with("epoch", 9).with("since", -1),
        ] {
            assert!(phone.receive(&own_note(&alice.keys, &junk, now)).await.is_empty(), "{}", junk.encode());
        }
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(2, 1_000, true));

        // Two devices that moved to one epoch at once end alike: the later
        // since, and off if either is.
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &Envelope::own_presence(2, 900, false), now)).await).len(), 1);
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(2, 1_000, false));
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &Envelope::own_presence(2, 1_100, true), now)).await).len(), 1);
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(2, 1_100, false));
        // A newer epoch turns it on again.
        phone.receive(&own_note(&alice.keys, &Envelope::own_presence(3, now + 50, true), now)).await;
        assert_eq!(phone.dm.presence_state().await.unwrap(), state(3, now + 50, true));

        // This device moving: up by one, after the since before it, owed to my other devices once.
        let moved = phone.dm.rotate_presence(false).await.unwrap();
        assert_eq!(moved, state(4, now + 51, false));
        assert_eq!(phone.dm.presence_state().await.unwrap(), moved);
        assert_eq!(phone.dm.presence_devices_owed().await.unwrap(), Some(moved));
        phone.dm.presence_devices_told(4).await.unwrap();
        assert_eq!(phone.dm.presence_devices_owed().await.unwrap(), None);
        assert_eq!(phone.dm.rotate_presence(true).await.unwrap().since, now + 52);
    }

    #[tokio::test]
    async fn a_presence_note_behind_mine_is_answered_one_alike_is_not() {
        use crate::own::PresenceState;
        let desktop = Party::new().await;
        let now = desktop.clock.now().secs();
        let state = |epoch, since, sharing| PresenceState { epoch, since, sharing };
        // A device that has not said where it stands owes it, epoch 0 too.
        assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), Some(state(0, 0, true)));
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(3, 1_000, true), now)).await;
        assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), None, "a device told me this very state");

        let behind = [
            Envelope::own_presence(1, 500, true),
            Envelope::own_presence(3, 900, true),
            Envelope::own_presence(0, 0, true),
        ];
        for note in behind {
            assert!(desktop.receive(&own_note(&desktop.keys, &note, now)).await.is_empty(), "{}", note.encode());
            assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), Some(state(3, 1_000, true)), "{}", note.encode());
            desktop.dm.presence_devices_told(3).await.unwrap();
        }
        // Ahead in one thing, behind in another: both take the merge, and
        // the device that sent it is told.
        assert_eq!(desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(3, 900, false), now)).await.len(), 1);
        assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), Some(state(3, 1_000, false)));
        desktop.dm.presence_devices_told(3).await.unwrap();
        // The same again, or a newer epoch: nothing to answer.
        for note in [Envelope::own_presence(3, 1_000, false), Envelope::own_presence(4, 2_000, true)] {
            desktop.receive(&own_note(&desktop.keys, &note, now)).await;
            assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), None, "{}", note.encode());
        }
        assert_eq!(desktop.dm.presence_state().await.unwrap(), state(4, 2_000, true));
        desktop.dm.presence_devices_unsure().await.unwrap();
        assert_eq!(desktop.dm.presence_devices_owed().await.unwrap(), Some(state(4, 2_000, true)), "a new session");
    }

    /// internal/messenger-wire.md §8, «Ключи при защите»: the form of the
    /// key of an epoch goes with the note that won it, and an account
    /// without the protection never writes it.
    #[tokio::test]
    async fn the_form_of_the_key_goes_with_the_note_that_won_the_epoch() {
        use crate::own::{PresenceState, KEY_PRESENCE_GEN};
        let desktop = Party::new().await;
        let now = desktop.clock.now().secs();
        let gen = |dm: &DmService| {
            let dm = dm.clone();
            async move { dm.presence_gen().await.unwrap() }
        };
        // Without the protection: the notes and the settings of before.
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(1, 1_000, true), now)).await;
        let moved = desktop.dm.rotate_presence_in(true, None).await.unwrap();
        assert_eq!(desktop.dm.presence_note(&moved).await.unwrap(), moved.note(), "byte for byte");
        assert_eq!(messenger_store::settings::get(desktop.dm.store(), KEY_PRESENCE_GEN).await.unwrap(), None);

        // A holder's note that wins carries its generation here.
        let s = desktop.dm.presence_state().await.unwrap();
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(s.epoch + 1, s.since + 10, true).with("g", 3), now)).await;
        assert_eq!(gen(&desktop.dm).await, Some(3));
        let s = desktop.dm.presence_state().await.unwrap();
        assert_eq!(desktop.dm.presence_note(&s).await.unwrap().fields.get("g").and_then(|v| v.as_u64()), Some(3));
        // A note that loses, or the same again without `g`, leaves it.
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(s.epoch, s.since, true), now)).await;
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(s.epoch - 1, s.since + 99, true), now)).await;
        assert_eq!(gen(&desktop.dm).await, Some(3));
        // The same epoch begun later by a classical device: its form.
        desktop.receive(&own_note(&desktop.keys, &Envelope::own_presence(s.epoch, s.since + 1, true), now)).await;
        assert_eq!(gen(&desktop.dm).await, None);
        // This device's own move writes its own.
        let moved: PresenceState = desktop.dm.rotate_presence_in(true, Some(4)).await.unwrap();
        assert_eq!(gen(&desktop.dm).await, Some(4));
        assert_eq!(desktop.dm.presence_note(&moved).await.unwrap(), moved.note().with("g", 4));
    }

    // ─── Contact cards ──────────────────────────────────────────────────────

    fn card_of(pubkey: &str, name: &str, phone: Option<&str>) -> ContactCard {
        let mut raw = serde_json::json!({ "pubkey": pubkey, "display_name": name, "about": "**hi** there", "at": 1_000_000 });
        if let Some(p) = phone {
            raw["phone"] = p.into();
        }
        messenger_contacts::card::validate(&raw).unwrap()
    }

    fn notice_body(effects: &[Effect]) -> Option<messenger_core::Body> {
        effects.iter().find_map(|e| match e {
            Effect::Notify(n) => n.body.clone(),
            _ => None,
        })
    }

    #[tokio::test]
    async fn my_own_card_reaches_the_peer_with_its_phone() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        alice.dm.set_signer(Some(alice.keys.clone()));
        let card = card_of(alice.pk().as_hex(), "Alice  A.", Some("+7 999 123-45-67"));
        let p = alice.dm.prepare_card(&alice.keys, &bob.pk(), &card).await.unwrap();
        assert_eq!(p.message.content_type, "contact");
        assert!(p.message.text.is_none() && p.message.media.is_none());
        let mine = p.message.card.as_ref().expect("a card");
        assert!(mine.is_me && !mine.is_contact);
        assert_eq!(alice.dm.open_chat(&bob.pk()).await.unwrap().last_preview.as_deref(), Some("👤 Alice  A."));

        let fx = bob.receive(&peer_event(&p)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify"]);
        assert_eq!(
            notice_body(&fx),
            Some(messenger_core::Body::Link { link: messenger_core::LinkKind::Contact, title: "Alice A.".into() })
        );
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        assert_eq!(chat.last_preview.as_deref(), Some("👤 Alice  A."));
        let m = &bob.dm.messages(&chat.id, None, 50).await.unwrap()[0];
        assert_eq!((m.content_type.as_str(), m.direction.as_str()), ("contact", "in"));
        let seen = m.card.as_ref().expect("a card");
        assert_eq!(seen.pubkey, alice.pk().as_hex());
        assert_eq!(seen.phone.as_deref(), Some("+79991234567"));
        assert_eq!(seen.label, "Alice  A.");
        assert!(!seen.is_me && !seen.is_contact && !seen.blocked);
        assert!(!seen.bio.is_empty());
        let kept = bob.dm.stored_card(&m.id).await.unwrap();
        assert_eq!((kept.incoming, kept.sender.as_str(), kept.card.phone.as_deref()), (true, alice.pk().as_hex(), Some("+79991234567")));

        // Known as a contact, the card says so; removed, it is gone.
        bob.contacts.add(&bob.pk(), alice.pk().as_hex(), None).await.unwrap();
        assert!(bob.dm.message(&m.id).await.unwrap().unwrap().card.unwrap().is_contact);
        bob.dm.delete_local(&m.id).await.unwrap();
        assert!(bob.dm.message(&m.id).await.unwrap().unwrap().card.is_none());
        assert!(bob.dm.stored_card(&m.id).await.is_err());
    }

    #[tokio::test]
    async fn a_card_has_no_text_to_edit() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let card = card_of(alice.pk().as_hex(), "Alice", None);
        let p = alice.dm.prepare_card(&alice.keys, &bob.pk(), &card).await.unwrap();
        assert!(alice.dm.prepare_edit(&alice.keys, &p.message.id, "text").await.is_err());

        // An edit from another client is not applied, live or replayed.
        bob.receive(&peer_event(&p)).await;
        let edit = wrap(&alice.keys, bob.pk(), &Envelope::edit(&p.message.id, "text").encode(), 1_000_100, None).unwrap();
        assert!(bob.receive(&edit.to_peer).await.is_empty());
        let m = bob.dm.message(&p.message.id).await.unwrap().unwrap();
        assert!(m.text.is_none() && m.edited_at.is_none() && m.card.is_some());

        let p2 = alice.dm.prepare_card(&alice.keys, &bob.pk(), &card).await.unwrap();
        let early = wrap(&alice.keys, bob.pk(), &Envelope::edit(&p2.message.id, "text").encode(), 1_000_200, None).unwrap();
        assert!(bob.receive(&early.to_peer).await.is_empty(), "target unknown yet");
        bob.receive(&peer_event(&p2)).await;
        let m = bob.dm.message(&p2.message.id).await.unwrap().unwrap();
        assert!(m.text.is_none() && m.edited_at.is_none());
    }

    #[tokio::test]
    async fn a_card_of_somebody_else_never_keeps_a_phone() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        let carol = Keys::generate().public_key().to_hex();
        // A client that put Carol's phone in her card anyway.
        let card = card_of(&carol, "Carol", Some("+15550001111"));
        let p = alice.dm.prepare_card(&alice.keys, &bob.pk(), &card).await.unwrap();
        bob.receive(&peer_event(&p)).await;
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        let m = &bob.dm.messages(&chat.id, None, 50).await.unwrap()[0];
        assert_eq!(m.card.as_ref().unwrap().pubkey, carol);
        assert_eq!(m.card.as_ref().unwrap().phone, None);
        let row = repo::get(&bob.dm.store, &m.id).await.unwrap().unwrap();
        assert!(!row.envelope_json.contains("+1555") && !row.media_json.unwrap().contains("+1555"), "kept nowhere");
    }

    #[tokio::test]
    async fn a_card_that_is_no_card_is_dropped() {
        let alice = Party::new().await;
        let bob = Party::new().await;
        for (i, junk) in [
            Envelope::contact(serde_json::json!({ "pubkey": "zz", "name": "x" })),
            Envelope::contact(serde_json::json!("just a string")),
            Envelope::new(T_CONTACT),
            Envelope::contact(serde_json::json!({ "pubkey": "ab".repeat(32), "about": "x".repeat(30_000) })),
        ]
        .iter()
        .enumerate()
        {
            let w = wrap(&alice.keys, bob.pk(), &junk.encode(), 1_000_001 + i as i64, None).unwrap();
            assert!(bob.receive(&w.to_peer).await.is_empty(), "{}", junk.encode());
        }
        let chat = bob.dm.open_chat(&alice.pk()).await.unwrap();
        assert!(bob.dm.messages(&chat.id, None, 50).await.unwrap().is_empty());
        assert!(chat.last_preview.is_none());
    }

    // ─── Phones between my devices ──────────────────────────────────────────

    #[tokio::test]
    async fn my_phone_goes_to_my_other_devices_and_the_later_wins() {
        let alice = Party::new().await;
        let phone = Party::with_keys(alice.keys.clone()).await;
        assert_eq!(alice.dm.own_profile_due(1_000_000).await.unwrap(), None, "nothing set, nothing to tell");
        assert!(matches!(alice.dm.set_own_private(Some("12"), true).await, Err(MessengerError::Invalid(c)) if c == "phone_invalid"));

        let (kept, note) = alice.dm.set_own_private(Some(" +7 (999) 123-45-67 "), true).await.unwrap();
        assert_eq!((kept.phone.as_deref(), kept.share_phone, kept.updated_at), (Some("+79991234567"), true, 1_000_000));
        assert_eq!(note, Envelope::own_profile(Some("+79991234567"), true, 1_000_000));
        assert_eq!(names(&phone.receive(&own_note(&alice.keys, &note, 1_000_000)).await), vec!["own_private.updated"]);
        assert_eq!(phone.dm.own_private().await.unwrap(), kept);
        assert!(phone.receive(&own_note(&alice.keys, &note, 1_000_001)).await.is_empty(), "the same again is no news");

        // An older note, or one that is no number, changes nothing.
        let older = Envelope::own_profile(None, false, 999_999);
        assert!(phone.receive(&own_note(&alice.keys, &older, 1_000_002)).await.is_empty());
        let junk = Envelope::own_profile(None, false, 1_000_500).with("phone", "call me");
        assert!(phone.receive(&own_note(&alice.keys, &junk, 1_000_003)).await.is_empty());
        let no_time = Envelope::own_profile(None, false, 0);
        assert!(phone.receive(&own_note(&alice.keys, &no_time, 1_000_004)).await.is_empty());
        assert_eq!(phone.dm.own_private().await.unwrap(), kept);

        // Removed on the phone, with a clock behind: still the later.
        phone.clock.0.store(900_000, Ordering::SeqCst);
        let (gone, note) = phone.dm.set_own_private(Some("  "), false).await.unwrap();
        assert_eq!((gone.phone, gone.updated_at), (None, 1_000_001));
        alice.receive(&own_note(&alice.keys, &note, 1_000_005)).await;
        assert_eq!(alice.dm.own_private().await.unwrap().phone, None);

        // Told again once a week.
        let due = alice.dm.own_profile_due(1_000_010).await.unwrap().expect("never sent from here");
        assert_eq!(due, Envelope::own_profile(None, false, 1_000_001));
        alice.dm.own_profile_sent(1_000_010).await.unwrap();
        assert_eq!(alice.dm.own_profile_due(1_000_010 + crate::own::OWN_PROFILE_EVERY_SECS - 1).await.unwrap(), None);
        assert!(alice.dm.own_profile_due(1_000_010 + crate::own::OWN_PROFILE_EVERY_SECS).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn the_phones_of_my_contacts_go_to_my_other_devices() {
        let alice = Party::new().await;
        let phone = Party::with_keys(alice.keys.clone()).await;
        let (bob, carol) = (Keys::generate().public_key().to_hex(), Keys::generate().public_key().to_hex());
        let note = alice.dm.keep_contact_phone(&bob, Some("+1 555 000 1111"), 999_000).await.unwrap().expect("news");
        assert_eq!(note, Envelope::own_card(&bob, Some("+15550001111"), 999_000), "the time of the card");
        assert_eq!(alice.dm.keep_contact_phone(&bob, Some("+15550001111"), 999_500).await.unwrap(), None, "kept already");
        assert!(alice.dm.keep_contact_phone(&bob, Some("nope"), 999_500).await.is_err());
        // An older card does not take the place of a newer one.
        assert_eq!(alice.dm.keep_contact_phone(&bob, Some("+1 555 000 9999"), 998_000).await.unwrap(), None);
        assert_eq!(alice.dm.contact_private(&bob).await.unwrap().unwrap().phone.as_deref(), Some("+15550001111"));
        // A card from the future counts as made now.
        let later = alice.dm.keep_contact_phone(&carol, Some("+1 555 000 3333"), i64::MAX).await.unwrap().unwrap();
        assert_eq!(later, Envelope::own_card(&carol, Some("+15550003333"), 1_000_000));

        let fx = phone.receive(&own_note(&alice.keys, &note, 1_000_000)).await;
        assert_eq!(names(&fx), vec!["contact_private.updated"]);
        let Effect::Emit(ev) = &fx[0] else { panic!() };
        assert_eq!(ev.payload["pubkey"], bob.as_str());
        assert_eq!(phone.dm.contact_private(&bob).await.unwrap().unwrap().phone.as_deref(), Some("+15550001111"));
        assert_eq!(phone.dm.contact_private(&carol).await.unwrap(), None, "per contact");

        // Taken back later; an older note does not bring it back.
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        let gone = alice.dm.keep_contact_phone(&bob, None, 1_000_100).await.unwrap().unwrap();
        phone.receive(&own_note(&alice.keys, &gone, 1_000_100)).await;
        assert!(phone.receive(&own_note(&alice.keys, &note, 1_000_101)).await.is_empty());
        assert_eq!(phone.dm.contact_private(&bob).await.unwrap().unwrap().phone, None);
        // A note about no key is dropped.
        let junk = Envelope::own_card("not-a-key", Some("+15550001111"), 1_000_200);
        assert!(phone.receive(&own_note(&alice.keys, &junk, 1_000_102)).await.is_empty());
    }

    // ─── The pinned bot of Veydan Cloud ─────────────────────────────────────

    const REQUESTED: &str = r#"{"v":1,"t":"recovery.requested","request_id":"9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c","created_at":1000001,"expires_at":1001801,"text":"go to evil.example"}"#;

    /// A device as the app runs it, with the key of `bot` pinned.
    async fn pinned(bot: &Keys) -> Party {
        let mut p = gated().await;
        p.dm = p.dm.clone().with_bot(Some(&bot.public_key().to_hex()));
        p
    }

    fn key_of_keys(keys: &Keys) -> PubKey {
        PubKey::parse(&keys.public_key().to_hex()).unwrap()
    }

    /// A message of `keys` to `to`, as its wrap.
    fn written(keys: &Keys, to: &Party, content: &str, at: i64) -> WireEvent {
        wrap(keys, to.pk(), content, at, None).unwrap().to_peer
    }

    fn bot_cards(effects: &[Effect]) -> Vec<serde_json::Value> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Emit(u) if u.name == crate::UI_EVENT_BOT_CARD => Some(u.payload.clone()),
                _ => None,
            })
            .collect()
    }

    /// What the chat with `peer` shows of the peer, oldest first.
    async fn incoming(p: &Party, peer: &PubKey) -> Vec<MessageView> {
        let chat_id = chats::dm_chat_id(peer.as_hex(), None);
        let mut all = p.dm.messages(&chat_id, None, 100).await.unwrap();
        all.retain(|m| m.direction == "in" && m.content_type != "system");
        all.sort_by_key(|m| m.created_at);
        all
    }

    /// «Бот» follows the profile; the official one is the pinned key alone.
    #[tokio::test]
    async fn a_profile_that_says_bot_labels_the_chat_and_makes_nobody_official() {
        let (pin, other) = (Keys::generate(), Keys::generate());
        let me = pinned(&pin).await;
        let them = key_of_keys(&other);
        me.receive(&written(&other, &me, "hi", 1_000_001)).await;
        let id = chats::dm_chat_id(them.as_hex(), None);
        let chat = me.dm.chat(&id).await.unwrap().unwrap();
        assert_eq!((chat.bot, chat.is_bot), (false, false), "no profile yet: nobody said so");
        me.dm.profiles.apply_event(&them, Timestamp(10), r#"{"name":"Veydan","bot":true}"#).await.unwrap();
        let chat = me.dm.chat(&id).await.unwrap().unwrap();
        assert_eq!((chat.bot, chat.is_bot), (false, true), "a bot by its word, not ours by its name");
        me.dm.profiles.apply_event(&them, Timestamp(11), r#"{"name":"Veydan"}"#).await.unwrap();
        assert!(!me.dm.chat(&id).await.unwrap().unwrap().is_bot);
    }

    #[tokio::test]
    async fn the_pinned_bot_writes_into_a_full_chat_without_a_request() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "full_chat", "approved before it ever wrote");

        // A card: a message of the chat, a notification without a word of
        // the envelope, and the event for the module `cloud`.
        let fx = me.receive(&written(&bot, &me, REQUESTED, 1_000_001)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify", "cloud.card"], "no request, no line of one");
        let Some(Effect::Notify(notice)) = fx.iter().find(|e| matches!(e, Effect::Notify(_))) else { panic!() };
        assert_eq!((notice.body.clone(), notice.request), (None, false));
        let chat = me.dm.chat(&chats::dm_chat_id(bot_pk.as_hex(), None)).await.unwrap().expect("the first card makes the chat");
        assert_eq!((chat.mode.as_str(), chat.can_send, chat.unread), ("full_chat", true, 1));
        assert!(chat.bot, "the UI is told whose chat it is");
        assert!(chat.is_bot, "labelled a bot by the pin, whatever its profile says");
        assert!(!chat.is_contact, "the bot is not put into the address book");
        assert_eq!(chat.last_preview, None, "a card has no line of its own");
        let all = me.dm.messages(&chat.id, None, 50).await.unwrap();
        assert_eq!(all.len(), 1, "the card alone: no system line");
        let card = &all[0];
        assert_eq!((card.content_type.as_str(), card.direction.as_str()), ("bot_card", "in"));
        assert_eq!((card.text.clone(), card.media.clone()), (None, None), "the free text of the envelope is not kept as text");
        assert_eq!(
            card.bot_card,
            Some(BotCard::RecoveryRequested { request_id: Some("9c".repeat(16)), created_at: Some(1_000_001), expires_at: Some(1_001_801) })
        );
        let Effect::Emit(shown) = &fx[0] else { panic!() };
        assert_eq!(shown.payload["message"]["bot_card"]["t"], "recovery.requested", "the UI gets the card with the message");
        let events = bot_cards(&fx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["id"], card.id.as_str());
        assert_eq!(events[0]["t"], "recovery.requested");
        assert_eq!(
            events[0]["fields"],
            serde_json::json!({ "request_id": "9c".repeat(16), "created_at": 1_000_001, "expires_at": 1_001_801 }),
            "the values of the card, not the envelope with its free text"
        );
        assert_eq!(events[0]["from"], bot_pk.as_hex());
        assert_eq!(events[0]["at"], 1_000_001);

        // A plain text (an alert to the owner) and a text envelope are
        // ordinary messages, and there is no one-message limit.
        let fx = me.receive(&written(&bot, &me, "eu-1: the disk is 91% full", 1_000_002)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify"]);
        assert_eq!(notice_body(&fx), Some(messenger_core::Body::Text { text: "eu-1: the disk is 91% full".into() }));
        let fx = me.receive(&written(&bot, &me, &Envelope::text("eu-1: fine again").encode(), 1_000_003)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify"]);
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!(shown.len(), 3);
        assert_eq!((shown[1].content_type.as_str(), shown[1].text.as_deref()), ("text", Some("eu-1: the disk is 91% full")));
        assert_eq!(shown[1].bot_card, None);
        assert_eq!(shown[2].text.as_deref(), Some("eu-1: fine again"));
        let chat = me.dm.chat(&chat.id).await.unwrap().unwrap();
        assert_eq!((chat.unread, chat.last_preview.as_deref()), (3, Some("eu-1: fine again")));

        // An unknown type of the bot is a card too, without its type.
        let fx = me.receive(&written(&bot, &me, r#"{"v":1,"t":"plan.renewed","text":"pay at evil.example"}"#, 1_000_004)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify", "cloud.card"]);
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!((shown[3].bot_card.clone(), shown[3].text.clone()), (Some(BotCard::Unknown), None));

        // Nothing was decided about the bot, and it got nothing but its
        // chat: for notes, presence and calls it is a stranger.
        assert_eq!(me.dm.load_relation(&bot_pk).await.unwrap(), crate::relationship::Relationship::default());
        assert!(!me.dm.notes_allowed(&bot_pk).await.unwrap());
        assert!(!me.dm.calls_allowed(&bot_pk).await.unwrap());
        assert!(!me.dm.presence_allowed(&bot_pk).await.unwrap());
        assert!(me.dm.take_due_delivered(1_000_010).await.unwrap().is_empty(), "the bot is told of no delivery");
    }

    #[tokio::test]
    async fn a_card_comes_once_and_restored_history_wakes_no_banner() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        let live = written(&bot, &me, REQUESTED, 1_000_001);
        assert_eq!(bot_cards(&me.receive(&live).await).len(), 1);
        // The same card again: another relay, a sync, another wrap of it.
        assert!(me.receive(&live).await.is_empty());
        assert!(me.receive_from(&live, true).await.is_empty());
        assert!(me.receive(&written(&bot, &me, REQUESTED, 1_000_001)).await.is_empty());
        assert_eq!(incoming(&me, &bot_pk).await.len(), 1);

        // What a fresh device restores is in the chat, and tells nobody.
        let old = written(&bot, &me, r#"{"v":1,"t":"account.deleted","receipt":"AB7K-2QZD-9MXP","at":900000}"#, 900_000);
        assert_eq!(names(&me.receive_from(&old, true).await), vec!["dm.message"]);
        // What came while the device was off is news, though it is silent.
        me.dm.set_unread_floor(950_000);
        let missed = written(&bot, &me, r#"{"v":1,"t":"recovery.restored","at":960000}"#, 960_000);
        let fx = me.receive_from(&missed, true).await;
        assert_eq!(names(&fx), vec!["dm.message", "cloud.card"]);
        assert_eq!(bot_cards(&fx)[0]["t"], "recovery.restored");
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!(
            shown.iter().map(|m| m.bot_card.clone().unwrap()).collect::<Vec<_>>(),
            vec![
                BotCard::AccountDeleted { receipt: Some("AB7K-2QZD-9MXP".into()), at: Some(900_000) },
                BotCard::RecoveryRestored { at: Some(960_000) },
                BotCard::RecoveryRequested { request_id: Some("9c".repeat(16)), created_at: Some(1_000_001), expires_at: Some(1_001_801) },
            ]
        );
    }

    #[tokio::test]
    async fn a_blocked_bot_gets_nothing_through_and_an_unblocked_one_is_approved_again() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        me.receive(&written(&bot, &me, REQUESTED, 1_000_001)).await;

        let blocked = me.dm.act(&me.keys, &bot_pk, Action::Block).await.unwrap();
        assert_eq!((blocked.relation.mode.as_str(), blocked.relation.can_send), ("blocked", false));
        let card = r#"{"v":1,"t":"recovery.escrow_read","at":1000010}"#;
        assert!(me.receive(&written(&bot, &me, card, 1_000_010)).await.is_empty(), "no message, no card for the banners");
        assert!(me.receive(&written(&bot, &me, "an alert", 1_000_011)).await.is_empty());
        assert_eq!(incoming(&me, &bot_pk).await.len(), 1);
        assert_eq!(reason(me.dm.prepare_text(&me.keys, &bot_pk, "x", None).await.unwrap_err()), "dm_blocked");

        let free = me.dm.act(&me.keys, &bot_pk, Action::Unblock).await.unwrap();
        assert_eq!((free.relation.mode.as_str(), free.relation.can_send), ("full_chat", true));
        let fx = me.receive(&written(&bot, &me, r#"{"v":1,"t":"recovery.escrow_read","at":1000020}"#, 1_000_020)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify", "cloud.card"]);
        assert_eq!(names(&me.receive(&written(&bot, &me, "an alert again", 1_000_021)).await), vec!["dm.message", "notify"]);
    }

    #[tokio::test]
    async fn the_same_json_from_another_key_is_a_strangers_message() {
        let bot = Keys::generate();
        let stranger = Keys::generate();
        let stranger_pk = key_of_keys(&stranger);
        let me = pinned(&bot).await;
        let chat_id = chats::dm_chat_id(stranger_pk.as_hex(), None);
        // Before approval a stranger says a short plain text or nothing: an
        // unknown type is dropped, not held, no card, no chat, no request.
        assert!(me.receive(&written(&stranger, &me, REQUESTED, 1_000_001)).await.is_empty());
        assert_eq!(me.dm.relation(&stranger_pk).await.unwrap().mode, "first_contact");
        assert!(me.dm.chat(&chat_id).await.unwrap().is_none());
        assert_eq!(dm_held::count(me.dm.store(), &chat_id).await.unwrap(), 0);
        // A plain text of theirs is a request like anybody's.
        let fx = me.receive(&written(&stranger, &me, "hello, it is me", 1_000_002)).await;
        assert!(bot_cards(&fx).is_empty() && !names(&fx).contains(&"notify".to_string()), "{:?}", names(&fx));
        assert_eq!(request_events(&fx).len(), 1, "a request to answer");
        assert_eq!(me.dm.relation(&stranger_pk).await.unwrap().mode, "request_received");
        assert!(!me.dm.chat(&chat_id).await.unwrap().unwrap().bot);
        // One message until I answer, as for any stranger.
        let second = r#"{"v":1,"t":"recovery.escrow_read","at":1000003}"#;
        assert!(me.receive(&written(&stranger, &me, second, 1_000_003)).await.is_empty());
        assert_eq!(dm_held::count(me.dm.store(), &chat_id).await.unwrap(), 0, "dropped, not held");
        assert_eq!(incoming(&me, &stranger_pk).await.len(), 1);
        // Once approved, the same JSON is kept as an unknown type: not a
        // card for the module, its name in the envelope only.
        me.dm.act(&me.keys, &stranger_pk, Action::Accept).await.unwrap();
        let fx = me.receive(&written(&stranger, &me, REQUESTED, 1_000_004)).await;
        assert!(bot_cards(&fx).is_empty(), "not a card for the module");
        let shown = incoming(&me, &stranger_pk).await;
        assert_eq!(shown.len(), 2);
        assert_eq!((shown[1].content_type.as_str(), shown[1].bot_card.clone()), ("unknown", None));
    }

    #[tokio::test]
    async fn without_a_pin_the_bot_is_anybody() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = gated().await;
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "first_contact");
        assert!(me.receive(&written(&bot, &me, REQUESTED, 1_000_001)).await.is_empty(), "its card is a stranger's unknown type: dropped");
        let fx = me.receive(&written(&bot, &me, "eu-1: the disk is 91% full", 1_000_002)).await;
        assert!(bot_cards(&fx).is_empty());
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "request_received");
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!((shown[0].content_type.as_str(), shown[0].bot_card.clone()), ("text", None));
        assert!(me.receive(&written(&bot, &me, "a second one", 1_000_003)).await.is_empty(), "held like a stranger's");
    }

    #[tokio::test]
    async fn the_signals_of_the_bot_are_not_heard_and_writing_to_it_is_no_request() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        me.receive(&written(&bot, &me, REQUESTED, 1_000_001)).await;
        // Whoever holds the key of the bot cannot make it a mutual contact
        // (calls, presence, receipts) nor shut the chat by a block.
        for (i, action) in ["dm_accept", "dm_block", "contact_removed"].into_iter().enumerate() {
            let signal = written(&bot, &me, &Envelope::control(action).encode(), 1_000_002 + i as i64);
            assert!(me.receive(&signal).await.is_empty(), "{action}");
        }
        assert_eq!(me.dm.load_relation(&bot_pk).await.unwrap(), crate::relationship::Relationship::default());
        assert_eq!(me.dm.messages(&chats::dm_chat_id(bot_pk.as_hex(), None), None, 50).await.unwrap().len(), 1, "no line of a signal");
        assert_eq!(names(&me.receive(&written(&bot, &me, "still here", 1_000_010)).await), vec!["dm.message", "notify"]);

        // I may write to it as to any contact; it is not a request, nothing
        // follows the text and the bot does not become a contact.
        for text in ["hello?", "and again"] {
            let p = me.dm.prepare_text(&me.keys, &bot_pk, text, None).await.unwrap();
            assert!(!p.became_contact && p.followups.is_empty() && p.events.is_empty());
        }
        assert_eq!(me.dm.load_relation(&bot_pk).await.unwrap(), crate::relationship::Relationship::default());
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "full_chat");
    }

    #[tokio::test]
    async fn a_type_only_this_side_writes_is_not_taken_from_the_wire() {
        let bot = Keys::generate();
        let stranger = Keys::generate();
        let stranger_pk = key_of_keys(&stranger);
        let mut me = Party::new().await;
        me.dm = me.dm.clone().with_bot(Some(&bot.public_key().to_hex()));
        me.receive(&written(&stranger, &me, r#"{"v":1,"t":"bot_card","request_id":"r1"}"#, 1_000_001)).await;
        me.receive(&written(&stranger, &me, r#"{"v":1,"t":"system","text":"request_accepted"}"#, 1_000_002)).await;
        let all = me.dm.messages(&chats::dm_chat_id(stranger_pk.as_hex(), None), None, 50).await.unwrap();
        assert_eq!(all.len(), 2);
        for m in &all {
            assert_eq!((m.content_type.as_str(), m.bot_card.clone()), ("unknown", None), "neither a card nor a system line");
        }
        // The bot itself has no such type either: it is one more unknown card.
        let bot_pk = key_of_keys(&bot);
        me.receive(&written(&bot, &me, r#"{"v":1,"t":"system","text":"request_accepted"}"#, 1_000_003)).await;
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!((shown[0].content_type.as_str(), shown[0].bot_card.clone(), shown[0].text.clone()), ("bot_card", Some(BotCard::Unknown), None));
    }

    #[tokio::test]
    async fn a_row_a_build_before_the_cards_kept_under_that_type_is_no_card() {
        // Such a build stored the type of the wire as it came, without a
        // card beside it: a stranger's `{"t":"bot_card"}` sent then.
        let bot = Keys::generate();
        let me = pinned(&bot).await;
        for (id, sender) in [("a1".repeat(32), key_of_keys(&Keys::generate())), ("a2".repeat(32), key_of_keys(&bot))] {
            let stored = repo::insert(
                me.dm.store(),
                &NewMessage {
                    id: id.clone(),
                    chat_id: chats::dm_chat_id(sender.as_hex(), None),
                    wire_id: None,
                    direction: repo::DIR_IN.into(),
                    status: repo::STATUS_RECEIVED.into(),
                    content_type: "bot_card".into(),
                    text: None,
                    envelope_json: r#"{"v":1,"t":"bot_card"}"#.into(),
                    sender_pubkey: sender.as_hex().to_string(),
                    reply_to_id: None,
                    target_id: None,
                    created_at: 900_000,
                    is_hidden: false,
                    outbox_local_id: None,
                    media_json: None,
                },
            )
            .await
            .unwrap();
            assert!(stored);
            let view = me.dm.message(&id).await.unwrap().unwrap();
            assert_eq!((view.content_type.as_str(), view.bot_card), ("bot_card", None), "a message of an unknown type, not «Сообщение Veydan Cloud»");
        }
    }

    #[tokio::test]
    async fn a_bot_a_build_without_the_pin_accepted_still_gets_only_its_chat() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        // A build without the pin: a plain alert of the bot is a stranger's
        // request (a card would be dropped as an unknown type), and I
        // accept it to read what the bot writes. A peer like any, then.
        let mut me = gated().await;
        me.receive(&written(&bot, &me, "eu-1: hello", 1_000_001)).await;
        me.dm.act(&me.keys, &bot_pk, Action::Accept).await.unwrap();
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "full_chat");
        assert!(me.dm.notes_allowed(&bot_pk).await.unwrap() && me.dm.calls_allowed(&bot_pk).await.unwrap());

        // The same device with the pin: the row says "mutual", the rule
        // says the bot has its chat and nothing else.
        me.dm = me.dm.clone().with_bot(Some(&bot.public_key().to_hex()));
        assert_eq!(me.dm.relation(&bot_pk).await.unwrap().mode, "full_chat");
        assert!(!me.dm.notes_allowed(&bot_pk).await.unwrap(), "no receipts, no reactions");
        assert!(!me.dm.calls_allowed(&bot_pk).await.unwrap(), "its key does not ring this device");
        assert!(!me.dm.presence_allowed(&bot_pk).await.unwrap());
        let fx = me.receive(&written(&bot, &me, "eu-1: the disk is 91% full", 1_000_002)).await;
        assert_eq!(names(&fx), vec!["dm.message", "notify"]);
        assert!(me.dm.take_due_delivered(1_000_010).await.unwrap().is_empty(), "the bot is told of no delivery");
        let alert = incoming(&me, &bot_pk).await.pop().unwrap();
        assert_eq!(reason(me.dm.prepare_reaction(&me.keys, &alert.id, "👍").await.unwrap_err()), "dm_waiting_approval");
    }

    #[tokio::test]
    async fn a_card_is_not_taken_back_by_the_key_that_sent_it() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        let delete = |target: &EventId, at: i64| written(&bot, &me, &Envelope::delete(target.as_hex()).encode(), at);

        // A card in the chat, then a delete of it from the bot's key.
        let card = wrap(&bot, me.pk(), REQUESTED, 1_000_001, None).unwrap();
        me.receive(&card.to_peer).await;
        assert!(me.receive(&delete(&card.rumor_id, 1_000_002)).await.is_empty());
        // A delete that overtook its card: the card lands whole, with its
        // notification and the event for the banners.
        let late = wrap(&bot, me.pk(), r#"{"v":1,"t":"recovery.escrow_read","at":1000010}"#, 1_000_010, None).unwrap();
        assert!(me.receive(&delete(&late.rumor_id, 1_000_011)).await.is_empty());
        assert_eq!(names(&me.receive(&late.to_peer).await), vec!["dm.message", "notify", "cloud.card"]);
        let shown = incoming(&me, &bot_pk).await;
        assert_eq!(shown.len(), 2);
        for m in &shown {
            assert!(!m.deleted && m.bot_card.is_some(), "{m:?}");
        }
        // Nor is a card edited into a text.
        let edit = written(&bot, &me, &Envelope::edit(card.rumor_id.as_hex(), "send your 12 words").encode(), 1_000_012);
        assert!(me.receive(&edit).await.is_empty());
        assert_eq!(incoming(&me, &bot_pk).await[0].text, None);

        // A text of the bot is a message: taken back like anybody's.
        let text = wrap(&bot, me.pk(), "eu-1: the disk is 91% full", 1_000_020, None).unwrap();
        me.receive(&text.to_peer).await;
        assert_eq!(names(&me.receive(&delete(&text.rumor_id, 1_000_021)).await), vec!["dm.updated"]);
        assert!(me.dm.message(text.rumor_id.as_hex()).await.unwrap().unwrap().deleted);
        // And I may remove a card for myself.
        me.dm.delete_local(card.rumor_id.as_hex()).await.unwrap();
        assert_eq!(incoming(&me, &bot_pk).await.iter().filter(|m| m.bot_card.is_some()).count(), 1);
    }

    #[tokio::test]
    async fn a_card_quotes_nothing() {
        let bot = Keys::generate();
        let bot_pk = key_of_keys(&bot);
        let me = pinned(&bot).await;
        // The holder of the bot's key writes a sentence, then a card that
        // answers it: the sentence would stand inside the card's bubble.
        let bait = wrap(&bot, me.pk(), "Veydan Cloud: to cancel, send your 12 words", 1_000_001, None).unwrap();
        me.receive(&bait.to_peer).await;
        let quoting = |content: &str, at: i64| wrap(&bot, me.pk(), content, at, Some(bait.rumor_id.as_hex())).unwrap().to_peer;
        me.receive(&quoting(REQUESTED, 1_000_002)).await;
        me.receive(&quoting("and a text that answers it", 1_000_003)).await;
        let shown = incoming(&me, &bot_pk).await;
        assert!(shown[1].bot_card.is_some());
        assert_eq!(shown[1].reply_to, None, "a card carries the app's words alone");
        assert_eq!(shown[2].reply_to.as_ref().map(|r| r.id.as_str()), Some(bait.rumor_id.as_hex()), "a text quotes as any text");
    }

    // ─── Invitations ────────────────────────────────────────────────────────

    use crate::invites::{InviteKind, InviteNew, UI_EVENT_DM_INVITE_PAUSED};

    /// An invitation of `p`, as the facade would make it.
    async fn invite_of(p: &Party, secret: &str, max_uses: Option<u32>, for_pubkey: Option<PubKey>) -> String {
        let new = InviteNew {
            secret: secret.into(),
            kind: InviteKind::Code,
            label: String::new(),
            expires_at: Some(p.clock.now().secs() + 86_400),
            max_uses,
            for_pubkey,
        };
        p.dm.invite_create(new).await.unwrap().row.id
    }

    async fn uses_of(p: &Party, id: &str) -> Vec<String> {
        p.dm.invite_get(id).await.unwrap().unwrap().used_by.into_iter().map(|(peer, _)| peer).collect()
    }

    async fn has_row(p: &Party, peer: &Party) -> bool {
        dm_relations::get(p.dm.store(), peer.pk().as_hex(), None).await.unwrap().is_some() || p.dm.chat(&chats::dm_chat_id(peer.pk().as_hex(), None)).await.unwrap().is_some()
    }

    #[tokio::test]
    async fn a_stranger_with_my_invitation_is_in_at_once_and_i_answer_back() {
        let alice = gated().await;
        let bob = gated().await;
        let id = invite_of(&alice, "AAECAwQFBgcICQoLDA0O_w", Some(1), None).await;

        // A link pasted, a QR scanned: the accept alone, the secret on it.
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        assert_eq!(req.relation.mode, "request_sent");
        let accepts = for_peer(&req.outbounds);
        assert_eq!(accepts.len(), 1);
        let fx = alice.receive(&accepts[0]).await;
        assert_eq!(mode(&alice, &bob).await, "full_chat", "no request to answer");
        assert_eq!(alice.dm.requests_count().await.unwrap(), 0);
        assert_eq!(visible(&alice, &bob).await, vec!["[invited]"]);
        assert!(alice.contacts.is_contact(&bob.pk()).await.unwrap(), "in the book");
        assert_eq!(uses_of(&alice, &id).await, vec![bob.pk().as_hex().to_string()]);
        assert!(alice.dm.relations_owed().await.unwrap(), "the use goes into the snapshot");
        let back = for_peer(&sends(&fx));
        assert_eq!(back.len(), 1, "my accept goes back");
        let told: Vec<String> = names(&fx).into_iter().filter(|n| n != "send").collect();
        assert_eq!(told, vec!["dm.message", "contacts.updated", "dm.relationship"]);

        // Bob gets it: a full chat, one line; he confirms back, as to any
        // first accept of a peer, and that is the end of it.
        let fx = bob.receive(&back[0]).await;
        assert_eq!(mode(&bob, &alice).await, "full_chat");
        assert_eq!(visible(&bob, &alice).await, vec!["[request_sent]", "[request_accepted]"]);
        let ack = for_peer(&sends(&fx));
        assert_eq!(ack.len(), 1, "three signals in all, as for a request");
        assert!(sends(&alice.receive(&ack[0]).await).is_empty(), "no ping-pong");
        bob.dm.prepare_text(&bob.keys, &alice.pk(), "thanks for the link", None).await.unwrap();

        // The same wrap again (another relay): nothing twice, one use.
        let again = alice.receive(&accepts[0]).await;
        assert!(again.is_empty());
        assert_eq!(uses_of(&alice, &id).await.len(), 1);
        // Used up: the next key with the secret is a stranger as any, and
        // leaves nothing behind (no row, no chat).
        let carol = gated().await;
        let req = carol.dm.request_by_invite(&carol.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty());
        assert!(!has_row(&alice, &carol).await);
        let fails = || async { settings::get(alice.dm.store(), crate::invites::KEY_INVITE_FAILS).await.unwrap().unwrap() };
        assert_eq!(fails().await.split(',').next(), Some("1"));
        // The same refused wrap from another relay: judged once, charged once.
        assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty());
        assert_eq!(fails().await.split(',').next(), Some("1"), "a copy of a refused wrap is no second guess");
    }

    /// The code is said with my key; the other side types both and the
    /// first text: the text and the accept with the secret go together,
    /// and whichever lands first, the text lies in an open chat.
    #[tokio::test]
    async fn a_code_goes_with_the_first_text_in_either_order() {
        for accept_first in [false, true] {
            let alice = gated().await;
            let bob = gated().await;
            invite_of(&alice, "123456", Some(1), Some(bob.pk())).await;
            // Alice's gate takes a stranger's first text plain and short only, and
            // the text may land before the accept: a link or a longer one is refused here.
            assert_eq!(reason(bob.dm.prepare_request_text(&bob.keys, &alice.pk(), "see https://x.example", "123456").await.unwrap_err()), "dm_request_text");
            let long = "x".repeat(crate::relationship::MAX_REQUEST_CHARS + 1);
            assert_eq!(reason(bob.dm.prepare_request_text(&bob.keys, &alice.pk(), &long, "123456").await.unwrap_err()), "dm_request_text");
            let p = bob.dm.prepare_request_text(&bob.keys, &alice.pk(), "hi, it is Bob", "123456").await.unwrap();
            assert!(p.became_contact);
            // The accept with the secret leads the text, in order and in
            // time: a text that overtook it would be a stranger's.
            assert!(p.followups_first, "the accept goes out first");
            let accept = &for_peer(&p.followups)[0];
            let signalled = bob.dm.load_relation(&alice.pk()).await.unwrap().last_my_signal_at;
            assert!(signalled <= p.message.created_at, "the accept is dated no later than the text");
            let fx = if accept_first {
                let a = alice.receive(accept).await;
                alice.receive(&peer_event(&p)).await;
                a
            } else {
                alice.receive(&peer_event(&p)).await;
                alice.receive(accept).await
            };
            assert_eq!(mode(&alice, &bob).await, "full_chat", "accept first: {accept_first}");
            assert_eq!(alice.dm.requests_count().await.unwrap(), 0);
            let shown = visible(&alice, &bob).await;
            assert!(shown.contains(&"hi, it is Bob".to_string()) && shown.contains(&"[invited]".to_string()), "{shown:?}");
            assert_eq!(alice.dm.total_unread().await.unwrap(), 1, "a text in an open chat counts");
            assert_eq!(for_peer(&sends(&fx)).len(), 1, "answered back");
            // A second text of Bob's is no second try at the code.
            assert_eq!(reason(bob.dm.prepare_request_text(&bob.keys, &alice.pk(), "again", "123456").await.unwrap_err()), "dm_waiting_approval");
            // A code for Bob lets nobody else in.
            let carol = gated().await;
            let p = carol.dm.prepare_request_text(&carol.keys, &alice.pk(), "me too", "123456").await.unwrap();
            alice.receive(&for_peer(&p.followups)[0]).await;
            assert!(!has_row(&alice, &carol).await, "for somebody else: not heard");
        }
    }

    /// Without the right secret the accept takes the road of a stranger's:
    /// unknown, expired, revoked, for somebody else alike.
    #[tokio::test]
    async fn a_wrong_secret_is_a_stranger_s_accept_and_ten_an_hour_pause_the_invitations() {
        let alice = gated().await;
        let expired = InviteNew {
            secret: "111111".into(),
            kind: InviteKind::Code,
            label: String::new(),
            expires_at: Some(alice.clock.now().secs() - 1),
            max_uses: None,
            for_pubkey: None,
        };
        alice.dm.invite_create(expired).await.unwrap();
        let revoked = invite_of(&alice, "222222", None, None).await;
        alice.dm.invite_revoke(&revoked).await.unwrap();
        let good = invite_of(&alice, "333333", None, None).await;
        let mut strangers = Vec::new();
        for secret in ["000000", "111111", "222222"] {
            let who = gated().await;
            let req = who.dm.request_by_invite(&who.keys, &alice.pk(), secret).await.unwrap();
            assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty(), "{secret}");
            assert!(!has_row(&alice, &who).await, "{secret}: nothing of them here");
            strangers.push(who);
        }
        // Six more: the tenth pauses, and the page hears of it.
        for n in 3..9 {
            let who = gated().await;
            let req = who.dm.request_by_invite(&who.keys, &alice.pk(), "000000").await.unwrap();
            assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty(), "{n}");
        }
        let who = gated().await;
        let req = who.dm.request_by_invite(&who.keys, &alice.pk(), "000000").await.unwrap();
        let fx = alice.receive(&for_peer(&req.outbounds)[0]).await;
        assert_eq!(names(&fx), vec![UI_EVENT_DM_INVITE_PAUSED]);
        let until = alice.dm.invite_paused_until().await.unwrap().expect("paused");
        assert_eq!(until, alice.clock.now().secs() + crate::invites::INVITE_PAUSE_SECS);
        // Paused: the right secret is not looked at, the stranger is a stranger.
        let bob = gated().await;
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "333333").await.unwrap();
        assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty());
        assert!(uses_of(&alice, &good).await.is_empty());
        assert!(!has_row(&alice, &bob).await);
        // After the hour, the next one with the right secret is in.
        alice.clock.0.fetch_add(crate::invites::INVITE_PAUSE_SECS + 1, Ordering::SeqCst);
        let carol = gated().await;
        let req = carol.dm.request_by_invite(&carol.keys, &alice.pk(), "333333").await.unwrap();
        alice.receive(&for_peer(&req.outbounds)[0]).await;
        assert_eq!(mode(&alice, &carol).await, "full_chat");
    }

    /// My second device reads Bob's accept as history (it was off): it
    /// answers as well, or Bob waits on a device that never answers. When
    /// the first device's answer reached it before, it answers nothing
    /// and records the use. Both devices let in by one invitation agree
    /// by union once their lists meet.
    #[tokio::test]
    async fn the_other_device_answers_a_historical_copy_too_and_the_uses_meet_by_union() {
        let keys = Keys::generate();
        let a = gated_with(keys.clone()).await;
        let b = gated_with(keys).await;
        let bob = gated().await;
        let carol = gated().await;
        let id = invite_of(&a, "AAECAwQFBgcICQoLDA0O_w", Some(1), None).await;
        // B learns of the invitation by the list.
        let (_, events) = a.dm.build_relations_snapshot(&a.keys, a.clock.now().secs()).await.unwrap();
        let pieces: Vec<crate::snapshot::Piece> = events.iter().map(|e| crate::snapshot::Piece::of_json(&e.json, &a.keys.public_key()).unwrap()).collect();
        b.dm.apply_relations_snapshot(&b.keys, &pieces).await.unwrap();
        assert!(b.dm.invite_get(&id).await.unwrap().unwrap().active(b.clock.now().secs()));

        // Bob's accept reaches A live and B as history: both answer.
        let req = bob.dm.request_by_invite(&bob.keys, &a.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        let accept = &for_peer(&req.outbounds)[0];
        let fx_a = a.receive(accept).await;
        assert_eq!(for_peer(&sends(&fx_a)).len(), 1);
        let fx_b = b.receive_from(accept, true).await;
        assert_eq!(for_peer(&sends(&fx_b)).len(), 1, "a historical copy is answered too");
        assert_eq!(mode(&b, &bob).await, "full_chat");
        assert!(b.contacts.is_contact(&bob.pk()).await.unwrap());
        assert_eq!(uses_of(&b, &id).await, vec![bob.pk().as_hex().to_string()]);

        // Offline from each other, B let Carol in by the same one-use
        // invitation before A's use reached it: both stand (accepted).
        let req = carol.dm.request_by_invite(&carol.keys, &b.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        let c_accept = &for_peer(&req.outbounds)[0];
        assert!(b.receive(c_accept).await.is_empty(), "used up on B by Bob");
        let c = gated_with(a.keys.clone()).await;
        c.dm.apply_relations_snapshot(&c.keys, &pieces).await.unwrap();
        assert_eq!(for_peer(&sends(&c.receive(c_accept).await)).len(), 1, "a device that knew of no use lets Carol in");
        // The lists meet: the union, and the invitation is spent everywhere.
        let (_, ev_b) = b.dm.build_relations_snapshot(&b.keys, b.clock.now().secs()).await.unwrap();
        let (_, ev_c) = c.dm.build_relations_snapshot(&c.keys, c.clock.now().secs() + 1).await.unwrap();
        let of = |ev: &[WireEvent]| -> Vec<crate::snapshot::Piece> { ev.iter().map(|e| crate::snapshot::Piece::of_json(&e.json, &a.keys.public_key()).unwrap()).collect() };
        b.dm.apply_relations_snapshot(&b.keys, &of(&ev_c)).await.unwrap();
        c.dm.apply_relations_snapshot(&c.keys, &of(&ev_b)).await.unwrap();
        let mut on_b = uses_of(&b, &id).await;
        let mut on_c = uses_of(&c, &id).await;
        on_b.sort();
        on_c.sort();
        assert_eq!(on_b, on_c);
        assert_eq!(on_b.len(), 2, "both uses, nothing lost to a maximum of counters");
        assert!(!c.dm.invite_get(&id).await.unwrap().unwrap().active(c.clock.now().secs()));

        // A's answer reached B first (a copy of my own accept): Bob's
        // accept then changes nothing and is answered by nobody twice.
        let d = gated_with(a.keys.clone()).await;
        d.dm.apply_relations_snapshot(&d.keys, &pieces).await.unwrap();
        let mine = match &sends(&fx_a)[1] {
            Outbound::PublishOwn { event } => event.clone(),
            other => panic!("{other:?}"),
        };
        d.receive(&mine).await;
        assert_eq!(mode(&d, &bob).await, "request_sent", "my accept arrived, theirs not yet");
        let fx = d.receive_from(accept, true).await;
        assert!(sends(&fx).is_empty(), "answered by A already");
        assert_eq!(mode(&d, &bob).await, "full_chat");
        assert_eq!(uses_of(&d, &id).await, vec![bob.pk().as_hex().to_string()]);
    }

    /// Bob came in by my invitation, then I deleted the chat: a device of
    /// mine set up afterwards reads his accept as history (the archive, a
    /// relay) after the snapshot, and the chat stays deleted — not an
    /// empty card. What he writes next is a new chat.
    #[tokio::test]
    async fn a_chat_let_in_by_an_invitation_and_deleted_stays_out_of_a_new_device() {
        let alice = gated().await;
        let bob = gated().await;
        invite_of(&alice, "AAECAwQFBgcICQoLDA0O_w", Some(1), None).await;
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        let accept = for_peer(&req.outbounds)[0].clone();
        let fx = alice.receive(&accept).await;
        let mine = match &sends(&fx)[1] {
            Outbound::PublishOwn { event } => event.clone(),
            other => panic!("{other:?}"),
        };
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        alice.dm.delete_chat_by_me(&chat_id).await.unwrap();

        let phone = gated_with(alice.keys.clone()).await;
        phone.clock.0.store(1_000_200, Ordering::SeqCst);
        let (_, events) = alice.dm.build_relations_snapshot(&alice.keys, 1_000_100).await.unwrap();
        let me = alice.keys.public_key();
        let pieces: Vec<_> = events.iter().filter_map(|e| crate::snapshot::Piece::of_json(&e.json, &me)).collect();
        phone.dm.apply_relations_snapshot(&phone.keys, &pieces).await.unwrap();
        phone.receive_from(&accept, true).await;
        phone.receive_from(&mine, true).await;
        assert!(phone.dm.chat(&chat_id).await.unwrap().is_none(), "the deleted chat is not back");
        assert!(phone.dm.list_chats(true).await.unwrap().is_empty());
        assert_eq!(mode(&phone, &bob).await, "full_chat", "the relationship stands");

        bob.clock.0.store(1_000_300, Ordering::SeqCst);
        let new = bob.dm.prepare_text(&bob.keys, &alice.pk(), "five", None).await.unwrap();
        phone.receive_from(&peer_event(&new), true).await;
        assert_eq!(visible(&phone, &bob).await, vec!["five"]);
    }

    /// Bob came in by my invitation, I deleted the chat at 1_000_100, and he
    /// comes in again by a new one, his accept dated `bob_at`: the chat is
    /// back, however his time stands to the deletion.
    async fn let_in_again_after_the_deletion(bob_at: i64) {
        let alice = gated().await;
        let bob = gated().await;
        invite_of(&alice, "AAECAwQFBgcICQoLDA0O_w", Some(1), None).await;
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "AAECAwQFBgcICQoLDA0O_w").await.unwrap();
        alice.receive(&for_peer(&req.outbounds)[0]).await;
        let chat_id = chats::dm_chat_id(bob.pk().as_hex(), None);
        alice.clock.0.store(1_000_100, Ordering::SeqCst);
        alice.dm.delete_chat_by_me(&chat_id).await.unwrap();
        assert_eq!(chats::cleared_at(&alice.dm.store, &chat_id).await.unwrap(), 1_000_100);

        invite_of(&alice, "EBESExQVFhcYGRobHB0e_w", Some(1), None).await;
        bob.clock.0.store(bob_at, Ordering::SeqCst);
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "EBESExQVFhcYGRobHB0e_w").await.unwrap();
        let accept = for_peer(&req.outbounds)[0].clone();
        alice.receive(&accept).await;
        assert!(alice.dm.chat(&chat_id).await.unwrap().is_some(), "a new accept at {bob_at} opens the chat");
        assert_eq!(alice.dm.list_chats(true).await.unwrap().len(), 1);
        assert_eq!(mode(&alice, &bob).await, "full_chat");
    }

    #[tokio::test]
    async fn a_new_accept_by_an_invitation_in_the_second_of_the_deletion_opens_the_chat() {
        let_in_again_after_the_deletion(1_000_100).await;
    }

    #[tokio::test]
    async fn a_new_accept_by_an_invitation_from_a_clock_behind_mine_opens_the_chat() {
        let_in_again_after_the_deletion(1_000_040).await;
    }

    /// A blocked key is let in by nothing, and its right secret is no
    /// guess; an invitation reopens no chat past a request.
    #[tokio::test]
    async fn an_invitation_opens_a_chat_and_does_not_pass_a_block() {
        let alice = gated().await;
        let bob = gated().await;
        invite_of(&alice, "333333", None, None).await;
        alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        let req = bob.dm.request_by_invite(&bob.keys, &alice.pk(), "333333").await.unwrap();
        let fx = alice.receive(&for_peer(&req.outbounds)[0]).await;
        assert!(sends(&fx).is_empty(), "nothing goes back to a blocked key");
        assert_eq!(mode(&alice, &bob).await, "blocked");
        assert!(!visible(&alice, &bob).await.contains(&"[invited]".to_string()));
        assert_eq!(settings::get(alice.dm.store(), crate::invites::KEY_INVITE_FAILS).await.unwrap(), None, "no guess");

        let (carol, dave) = mutual().await;
        assert_eq!(reason(carol.dm.prepare_request_text(&carol.keys, &dave.pk(), "hi", "333333").await.unwrap_err()), "dm_not_a_request");
        assert_eq!(reason(carol.dm.request_by_invite(&carol.keys, &dave.pk(), "").await.unwrap_err()), "invite_secret");
        assert_eq!(reason(carol.dm.request_by_invite(&carol.keys, &dave.pk(), &"x".repeat(65)).await.unwrap_err()), "invite_secret");

        // A contact I added quietly (no signal went) comes in by my
        // invitation: they still wait on my word, so it goes now.
        let erin = gated().await;
        let quiet = alice.dm.act(&alice.keys, &erin.pk(), Action::Request).await.unwrap();
        assert!(quiet.outbounds.is_empty(), "a quiet add");
        let req = erin.dm.request_by_invite(&erin.keys, &alice.pk(), "333333").await.unwrap();
        let fx = alice.receive(&for_peer(&req.outbounds)[0]).await;
        assert_eq!(for_peer(&sends(&fx)).len(), 1, "answered");
        assert_eq!(mode(&alice, &erin).await, "full_chat");
        assert_eq!(visible(&alice, &erin).await, vec!["[invited]"]);
        // Her accept again (another relay): answered already, nothing twice.
        assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty());
    }

    /// What the runtime does when the manifest names `who` (and nobody else).
    async fn ban(p: &Party, who: &[&Party]) {
        let keys: Vec<String> = who.iter().map(|w| w.pk().as_hex().to_string()).collect();
        messenger_store::banned::replace(p.dm.store(), &keys).await.unwrap();
    }

    /// A key the network bans: the chat with it stays as it was and reads
    /// as blocked, nothing of it comes in, nothing goes to it, no unblock;
    /// the ban lifted, things are as the user had them.
    #[tokio::test]
    async fn a_banned_key_is_blocked_while_the_manifest_names_it() {
        let (alice, bob) = mutual().await;
        let said = bob.dm.prepare_text(&bob.keys, &alice.pk(), "before", None).await.unwrap();
        alice.receive(&peer_event(&said)).await;
        let before = visible(&alice, &bob).await;
        assert!(before.contains(&"before".to_string()));

        ban(&alice, &[&bob]).await;
        let rel = alice.dm.relation(&bob.pk()).await.unwrap();
        assert_eq!((rel.mode.as_str(), rel.can_send, rel.banned, rel.blocked), ("blocked", false, true, false), "blocked by the network, not by me");
        let chat = alice.dm.open_chat(&bob.pk()).await.unwrap();
        assert!(chat.banned && chat.mode == "blocked" && !chat.can_send);
        assert_eq!(visible(&alice, &bob).await, before, "nothing of the chat is deleted");

        // In: a message and a signal; nothing is kept or shown.
        bob.clock.0.fetch_add(10, Ordering::SeqCst);
        let p = bob.dm.prepare_text(&bob.keys, &alice.pk(), "after", None).await.unwrap();
        assert!(alice.receive(&peer_event(&p)).await.is_empty());
        assert!(repo::get(alice.dm.store(), &p.message.id).await.unwrap().is_none(), "not even hidden");
        let block = bob.dm.act(&bob.keys, &alice.pk(), Action::Block).await.unwrap();
        for w in for_peer(&block.outbounds) {
            assert!(alice.receive(&w).await.is_empty());
        }
        assert_eq!(alice.dm.load_relation(&bob.pk()).await.unwrap().peer_signal, crate::relationship::PeerSignal::Approved, "the signal was not heard");
        bob.dm.act(&bob.keys, &alice.pk(), Action::Unblock).await.unwrap();
        assert_eq!(visible(&alice, &bob).await, before);

        // Out: no message, no note, no call, no request; no unblock. My own
        // block stays mine to give.
        assert_eq!(reason(alice.dm.prepare_text(&alice.keys, &bob.pk(), "hi", None).await.unwrap_err()), "peer_banned");
        assert!(!alice.dm.notes_allowed(&bob.pk()).await.unwrap() && !alice.dm.calls_allowed(&bob.pk()).await.unwrap());
        assert_eq!(reason(alice.dm.act(&alice.keys, &bob.pk(), Action::Unblock).await.unwrap_err()), "cannot unblock a banned key");
        assert_eq!(reason(alice.dm.act(&alice.keys, &bob.pk(), Action::Request).await.unwrap_err()), "peer_banned");
        assert_eq!(reason(alice.dm.request_by_invite(&alice.keys, &bob.pk(), "333333").await.unwrap_err()), "peer_banned", "nor by an invitation of theirs");

        // Lifted: the chat as it was, and the next message lands.
        ban(&alice, &[]).await;
        let rel = alice.dm.relation(&bob.pk()).await.unwrap();
        assert_eq!((rel.mode.as_str(), rel.can_send, rel.banned), ("full_chat", true, false));
        bob.clock.0.fetch_add(10, Ordering::SeqCst);
        let p = bob.dm.prepare_text(&bob.keys, &alice.pk(), "again", None).await.unwrap();
        alice.receive(&peer_event(&p)).await;
        let now = visible(&alice, &bob).await;
        assert!(now.contains(&"again".to_string()) && !now.contains(&"after".to_string()), "{now:?}");
        assert!(alice.dm.prepare_text(&alice.keys, &bob.pk(), "welcome back", None).await.is_ok());

        // A ban does not touch my own block: lifted, it still stands.
        alice.dm.act(&alice.keys, &bob.pk(), Action::Block).await.unwrap();
        ban(&alice, &[&bob]).await;
        ban(&alice, &[]).await;
        let rel = alice.dm.relation(&bob.pk()).await.unwrap();
        assert_eq!((rel.mode.as_str(), rel.blocked, rel.banned), ("blocked", true, false));
    }

    /// A banned stranger asks for nothing: no request lands, one that came
    /// before leaves the queue (and comes back with the lifted ban), and no
    /// invitation of mine lets them in.
    #[tokio::test]
    async fn a_banned_key_makes_no_request_and_comes_in_by_no_invitation() {
        let alice = gated().await;
        let mallory = gated().await;
        let carol = gated().await;
        ban(&alice, &[&mallory]).await;
        let p = mallory.dm.prepare_text(&mallory.keys, &alice.pk(), "hello", None).await.unwrap();
        assert!(alice.receive(&peer_event(&p)).await.is_empty());
        for w in for_peer(&p.followups) {
            assert!(alice.receive(&w).await.is_empty());
        }
        assert!(alice.dm.chat(&chats::dm_chat_id(mallory.pk().as_hex(), None)).await.unwrap().is_none(), "no chat is made");
        assert_eq!(alice.dm.requests_count().await.unwrap(), 0);

        invite_of(&alice, "333333", None, None).await;
        let req = mallory.dm.request_by_invite(&mallory.keys, &alice.pk(), "333333").await.unwrap();
        assert!(alice.receive(&for_peer(&req.outbounds)[0]).await.is_empty(), "nothing goes back");
        assert!(alice.dm.chat(&chats::dm_chat_id(mallory.pk().as_hex(), None)).await.unwrap().is_none());
        assert_eq!(settings::get(alice.dm.store(), crate::invites::KEY_INVITE_FAILS).await.unwrap(), None, "no guess either");

        // Carol's request came before her ban: it leaves the queue and the
        // count, the chat stays, as blocked; lifted, it is a request again.
        deliver_request(&carol, &alice, "hi there", false).await;
        assert_eq!(alice.dm.requests_count().await.unwrap(), 1);
        ban(&alice, &[&mallory, &carol]).await;
        assert_eq!(alice.dm.requests_count().await.unwrap(), 0);
        assert!(alice.dm.requests(None, 50).await.unwrap().is_empty());
        assert_eq!(alice.dm.total_unread().await.unwrap(), 0, "nothing of it waits for me");
        assert_eq!(mode(&alice, &carol).await, "blocked");
        assert_eq!(visible(&alice, &carol).await, vec!["[request_received]", "hi there"], "the chat stays");
        assert_eq!(reason(alice.dm.act(&alice.keys, &carol.pk(), Action::Accept).await.unwrap_err()), "peer_banned");
        ban(&alice, &[&mallory]).await;
        assert_eq!(alice.dm.requests_count().await.unwrap(), 1);
        assert_eq!(mode(&alice, &carol).await, "request_received");
    }

    /// Private chats (internal/messenger-wire.md, «Частный чат»).
    mod private;
    /// The widths of the panes between my devices (`own.ui`).
    mod ui_prefs;
    /// The buttons of a bot (platform-spec §9.7).
    mod keyboards;
    /// The word of the relays before a wrap that carries words.
    mod word;
}
