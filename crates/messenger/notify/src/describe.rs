// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! From a push to a notice: the event opened, the chat looked up, the
//! rules of the chat applied. Everything the app would decide about the
//! message is decided the same way here, from the same rows, only
//! nothing is written to them: the app writes when it runs. What is shown
//! is left for it as it came (`messenger_ingress::push_inbox`), so that the
//! chat the notification opens holds the message before a relay answers.

use crate::bundle::KeyBundle;
use crate::fetch;
use crate::focus;
use crate::notice::{Body, CallEnd, CallNotice, ChatKind, Notice, Outcome, Plain, Reason};
use crate::push::{PushData, PushKind};
use crate::settings::{Content, Settings};
use messenger_contacts::{ContactService, ProfileService};
use messenger_core::envelope::{
    KIND_PEER_NOTE_RUMOR, T_CALL_ANSWER, T_CALL_BUSY, T_CALL_DECLINE, T_CALL_END, T_CALL_INVITE, T_CONTACT, T_CONTROL, T_DELETE, T_EDIT, T_MEDIA,
    T_TEXT,
};
use messenger_core::traits::{Clock, SystemClock};
use messenger_core::{Envelope, EventSource, Inbound, MessengerConfig, MessengerError, PubKey, RawEvent, RelayUrl, Result, Timestamp};
use messenger_dm::pushtags::{author_key, author_mark};
use messenger_dm::relationship::{inbound_decision, screen_mode, InboundDecision, InboundKind, ScreenMode};
use messenger_dm::body::body_of;
use messenger_dm::{DmPeer, DmService};
use messenger_groups::wire::{self, Opened, T_INVITE, T_JOIN_REQUEST, T_WELCOME};
use messenger_groups::service::{invite_standing_in, InviteStanding, MEMBERSHIP_JOINED};
use messenger_ingress::classify::KIND_DM_RUMOR;
use messenger_ingress::push_inbox;
use messenger_store::{banned, calls, chats, groups, messages, servers, Store};
use nostr::key::Keys;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Says what the push is about. `data_dir` is the messenger's data
/// directory, the one with `messenger.db` in it.
/// Without keys (the app has a lock, or the settings want nothing said)
/// only what the database knows of the chat is told: the group's name;
/// of a muted group nothing. A push the server marked as a call is the
/// exception: without keys it says nothing at all ([`Reason::NoKeys`]),
/// since "something came" is no call, and a call rings now or never.
pub async fn describe(data_dir: &Path, bundle: Option<&KeyBundle>, push: &PushData) -> Result<Outcome> {
    describe_as(&MessengerConfig::new(data_dir), bundle, push).await
}

/// [`describe`] with the app's own configuration: its data directory and
/// the pinned key of the bot of Veydan Cloud (`bot_pubkey`), whose messages
/// are no request and whose cards are told without a word of theirs, as
/// the app takes them (`DmService::with_bot`).
pub async fn describe_as(config: &MessengerConfig, bundle: Option<&KeyBundle>, push: &PushData) -> Result<Outcome> {
    describe_in(config, bundle, push, false).await
}

/// [`describe_as`] for a phone a push woke: a message to show is not shown
/// while another device of mine is reading its chat ([`crate::focus`],
/// one question to my relays), so the phone shows nothing of a chat the
/// user is reading on the computer ([`Reason::ReadElsewhere`]). A call
/// rings as it does.
pub async fn describe_on_phone(config: &MessengerConfig, bundle: Option<&KeyBundle>, push: &PushData) -> Result<Outcome> {
    describe_in(config, bundle, push, true).await
}

/// `on_phone`: a message to show is quiet while its chat is read elsewhere.
async fn describe_in(config: &MessengerConfig, bundle: Option<&KeyBundle>, push: &PushData, on_phone: bool) -> Result<Outcome> {
    let store = Store::open_read_only(config).await?;
    let out = match bundle {
        Some(bundle) => match bundle.keys() {
            Ok(keys) => {
                // The post-quantum secret of the account, when the bundle
                // carries one, and after it the secrets it replaced on
                // this device: a hybrid wrap opens with one of them and
                // with nothing else. Without them (a device not confirmed,
                // a bundle from before the secret, one whose secret does
                // not read) such a wrap is one that waits for the secret
                // (`Classified::Sealed`): told without a word of it — on a
                // device that holds no secret or is to be confirmed. On
                // one that holds the secret of its account a hybrid wrap
                // nothing opens is what a NIP-44 wrap that does not open
                // is: nothing (`KeyBundle::sealed_waits`).
                let kem = match bundle.held() {
                    Ok(held) => held,
                    Err(e) => {
                        eprintln!("messenger notify: {e}");
                        None
                    }
                };
                let sealed_waits = bundle.sealed_waits(kem.is_some());
                let focus_form = focus::form_of_bundle(bundle);
                let describe = Describe::new(store.clone(), keys.clone(), kem, sealed_waits, config.bot_pubkey.as_deref(), config.push_inbox_dir());
                match (describe.run(bundle, push).await, on_phone) {
                    (Ok(Outcome::Show(notice)), true) => match notice.chat.as_deref() {
                        Some(chat)
                            if match &focus_form {
                                Some(form) => focus::read_elsewhere(&store, &keys, form, chat, SystemClock.now().secs()).await,
                                None => false,
                            } =>
                        {
                            Ok(Outcome::Quiet { reason: Reason::ReadElsewhere })
                        }
                        _ => Ok(Outcome::Show(notice)),
                    },
                    (out, _) => out,
                }
            }
            Err(e) => Err(e),
        },
        None if push.call => Ok(Outcome::Quiet { reason: Reason::NoKeys }),
        None => plain(&store, push).await.map(told_plain),
    };
    store.close().await;
    out
}

struct Describe {
    store: Store,
    keys: Keys,
    /// The post-quantum keys of the account, beside `keys`: the one of
    /// its secret and those of the secrets that one replaced.
    kem: Option<messenger_giftwrap::Held>,
    /// Whether a hybrid wrap to me that `kem` does not open waits for the
    /// secret of the account (`KeyBundle::sealed_waits`).
    sealed_waits: bool,
    me: PubKey,
    contacts: ContactService,
    dm: DmService,
    /// Where what is shown is left for the app.
    inbox: PathBuf,
}

impl Describe {
    fn new(store: Store, keys: Keys, kem: Option<messenger_giftwrap::Held>, sealed_waits: bool, bot: Option<&str>, inbox: PathBuf) -> Self {
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let dm = DmService::new(store.clone(), contacts.clone(), profiles, Arc::new(SystemClock)).with_bot(bot);
        let me = PubKey::parse(&keys.public_key().to_hex()).expect("a public key is 64 hex chars");
        Self { store, keys, kem, sealed_waits, me, contacts, dm, inbox }
    }

    async fn run(&self, bundle: &KeyBundle, push: &PushData) -> Result<Outcome> {
        let settings = Settings::load(&self.store).await?;
        // A push of a group the network closes says nothing, under any
        // settings: the app takes nothing of the group in.
        if let Some(group_id) = &push.group_id {
            if banned::group_contains(&self.store, group_id).await? {
                return Ok(Outcome::Quiet { reason: Reason::Blocked });
            }
        }
        let (mut plain, muted) = plain(&self.store, push).await?;
        // A muted group tells nothing, opened or not; a call still rings.
        if muted && !push.call {
            return Ok(Outcome::Quiet { reason: Reason::Muted });
        }
        if settings.content == Content::None || bundle.calls_only {
            // Nothing of a message is said, so no message is opened. A
            // call is the one thing that is: a ring is not a word of the
            // content, and a phone that says "only that something came"
            // must still ring (and stop ringing). The push says whether
            // it carries a call (anyone can say so on the outside, so the
            // wrap is opened and the call rings from a mutual contact
            // only, with no name). A push so marked never says "something
            // came": where a ring was due, that is the notification of
            // nothing. What opens and is no call and no end of one is
            // quiet (`NotACall`), what cannot be had is quiet
            // (`Unreachable`), and what cannot be read is an error, as
            // it is with the content shown.
            if push.call {
                let outcome = self.call_only(&settings, push, &plain).await?;
                return Ok(outcome.unwrap_or(Outcome::Quiet { reason: Reason::NotACall }));
            }
            return Ok(Outcome::Plain(plain));
        }

        let Some(raw) = self.event_of(push).await? else {
            if push.call {
                return Ok(Outcome::Quiet { reason: Reason::Unreachable });
            }
            return Ok(Outcome::Plain(plain));
        };
        if raw.kind == messenger_ingress::classify::KIND_GROUP_MESSAGE && self.written_by_me(&raw) {
            return Ok(Outcome::Quiet { reason: Reason::Own });
        }

        let inbound = match messenger_ingress::classify_sealed(&raw, Some(&self.keys), messenger_giftwrap::Kems::of(self.kem.as_ref())) {
            messenger_ingress::Classified::Is(inbound) => inbound,
            // A hybrid wrap to me that no key of the bundle opens, on a
            // device without a secret or to be confirmed: something came,
            // and that is all the phone can say — the same whether the
            // push says it carries a call, since who calls and which call
            // are inside the wrap and nothing rings without them. Who
            // wrote is inside too, so a muted chat is not known here. The
            // wrap is not left for the app as a message shown is: the app
            // keeps it to wait when a relay brings it (`msg_pq_pending`),
            // and nothing marks it seen. Marked `waits`: the phone shows
            // it for a push marked as a call too, where it drops every
            // other «something came». One whose outside says it ends a
            // ringing is no word for the person (`ends_a_ringing`).
            messenger_ingress::Classified::Sealed if self.sealed_waits && ends_a_ringing(&raw) => {
                return Ok(Outcome::Quiet {
                    reason: Reason::NotAMessage,
                })
            }
            messenger_ingress::Classified::Sealed if self.sealed_waits => return Ok(Outcome::Plain(Plain { waits: true, ..plain })),
            // The same wrap on a device that holds the secret of its
            // account: anyone can publish one, and the push server
            // forwards it by its kind and tags. It is told as a NIP-44
            // wrap that does not open is — not at all — or a stranger
            // would reach the screen past the requests, the block list
            // and the muted chats.
            messenger_ingress::Classified::Sealed => return Ok(Outcome::Quiet { reason: Reason::Invalid }),
        };
        let outcome = match inbound {
            Inbound::Dm(dm) => self.dm_notice(dm, &settings, push.count).await?,
            // The event may name another group than the push did.
            Inbound::Group(g) if banned::group_contains(&self.store, &g.group_id).await? => Outcome::Quiet { reason: Reason::Blocked },
            Inbound::Group(g) => match bundle.group_key(&g.group_id, g.key_id.as_deref().unwrap_or_default()) {
                Some(key) => self.group_notice(&g.group_id, &key, &g.ciphertext, &settings, push.count).await?,
                // A key this device does not have yet: the app will, when it runs.
                None => {
                    let chat = groups::group_chat_id(&g.group_id);
                    if chats::is_muted(&self.store, &chat).await? {
                        return Ok(Outcome::Quiet { reason: Reason::Muted });
                    }
                    plain.chat = Some(chat);
                    Outcome::Plain(plain)
                }
            },
            _ => Outcome::Quiet { reason: Reason::Invalid },
        };
        // The message the notification shows waits in the chat it opens,
        // before the app reaches a relay. A message that stays quiet is
        // the relay's to bring: nothing was promised of it. An invitation
        // that rings waits there too, and the end of a ringing: the app
        // started by an answer has the call at once, and does not wait
        // for a relay to bring what the phone already holds.
        if matches!(outcome, Outcome::Show(_) | Outcome::Call(_) | Outcome::CallEnd(_)) {
            self.leave(&raw);
        }
        Ok(outcome)
    }

    /// Leaves `raw` for the app (`push_inbox`); a failure is said and
    /// costs nothing: the relay brings the event.
    fn leave(&self, raw: &messenger_core::RawEvent) {
        if let Err(e) = push_inbox::keep(&self.inbox, raw) {
            eprintln!("messenger notify: the event is not left for the app: {e}");
        }
    }


    /// The push opened for a call and nothing else: the invitation of a
    /// mutual contact rings (`Some`, with no name and no picture under
    /// the settings that brought us here), the end of a call stops the
    /// ringing; any other content is left unread (`None`).
    async fn call_only(&self, settings: &Settings, push: &PushData, plain: &Plain) -> Result<Option<Outcome>> {
        let Some(raw) = self.event_of(push).await? else {
            return Ok(Some(Outcome::Quiet { reason: Reason::Unreachable }));
        };
        let outcome = self.call_in(settings, &raw, plain).await?;
        // Left for the app, as under any settings (`run`).
        if matches!(outcome, Some(Outcome::Call(_) | Outcome::CallEnd(_))) {
            self.leave(&raw);
        }
        Ok(outcome)
    }

    /// What `raw` says of a call, for [`Describe::call_only`].
    async fn call_in(&self, settings: &Settings, raw: &messenger_core::RawEvent, plain: &Plain) -> Result<Option<Outcome>> {
        let dm = match messenger_ingress::classify_sealed(raw, Some(&self.keys), messenger_giftwrap::Kems::of(self.kem.as_ref())) {
            messenger_ingress::Classified::Is(Inbound::Dm(dm)) => dm,
            messenger_ingress::Classified::Is(_) => return Ok(None),
            // A hybrid wrap no key of the bundle opens, on a device
            // without a secret or to be confirmed: whether it is a call is
            // not known, so it is told
            // as what it is, something that came (see `run`) — unless its
            // outside says it ends a ringing (`ends_a_ringing`).
            messenger_ingress::Classified::Sealed if self.sealed_waits && ends_a_ringing(raw) => {
                return Ok(Some(Outcome::Quiet {
                    reason: Reason::NotAMessage,
                }))
            }
            messenger_ingress::Classified::Sealed if self.sealed_waits => return Ok(Some(Outcome::Plain(Plain { waits: true, ..plain.clone() }))),
            // Anywhere else it is nothing, as any wrap that does not open.
            messenger_ingress::Classified::Sealed => return Ok(None),
        };
        if dm.rumor_kind == KIND_PEER_NOTE_RUMOR {
            return self.call_signal(&dm).await.map(Some);
        }
        if dm.rumor_kind != KIND_DM_RUMOR || dm.sender == self.me {
            return Ok(None);
        }
        let Ok(envelope) = Envelope::parse(&dm.content) else { return Ok(None) };
        if envelope.t != T_CALL_INVITE {
            return Ok(None);
        }
        let Some(chat) = self.chat_of(&dm, dm.sender.clone()).await? else { return Ok(Some(Outcome::Quiet { reason: Reason::NotForMe })) };
        if self.dm.load_relation(&chat).await?.blocked || self.dm.is_banned(&dm.sender).await? {
            return Ok(Some(Outcome::Quiet { reason: Reason::Blocked }));
        }
        // No name and no picture, as nothing of the content is shown.
        let settings = Settings { content: Content::None, ..*settings };
        self.call_notice(&chat, &envelope, dm.created_at.0, &settings).await.map(Some)
    }

    /// A note of a call (kind 30079) that reached the phone by push: the
    /// ones that end a ringing (see [`CallEnd`]) say so; every other
    /// signal of a call, and every other note, is the app's.
    async fn call_signal(&self, dm: &messenger_core::DmInbound) -> Result<Outcome> {
        let quiet = Ok(Outcome::Quiet { reason: Reason::NotAMessage });
        let Ok(envelope) = Envelope::parse(&dm.content) else { return quiet };
        let Some(call_id) = envelope.str_field("call_id").filter(|id| is_call_id(id)) else { return quiet };
        let ends = if dm.sender == self.me {
            // My other device took, declined or ended the call, or was
            // busy with another: this phone stops ringing for it.
            matches!(envelope.t.as_str(), T_CALL_ANSWER | T_CALL_DECLINE | T_CALL_BUSY | T_CALL_END)
        } else {
            // The caller gave up before I answered. The caller's other
            // words (an answer, a refusal) are for the app that calls.
            match self.chat_of(dm, dm.sender.clone()).await? {
                Some(chat) => envelope.t == T_CALL_END && self.dm.calls_allowed(&chat).await?,
                None => false,
            }
        };
        if !ends {
            return quiet;
        }
        Ok(Outcome::CallEnd(CallEnd { call_id: call_id.to_string() }))
    }

    /// The chat a pushed wrap of `peer` is of, as the app files it
    /// (`DmService::server_of_inbound`): by its `srv` tag, the relay the
    /// push names, or the home chat. `None`: a server this device does not
    /// have, whose wrap the app drops.
    async fn chat_of(&self, dm: &messenger_core::DmInbound, peer: PubKey) -> Result<Option<DmPeer>> {
        Ok(self.dm.server_of_inbound(dm).await?.map(|server| DmPeer::on(peer, server.as_deref())))
    }

    async fn event_of(&self, push: &PushData) -> Result<Option<RawEvent>> {
        let json: serde_json::Value = match (&push.event, &push.event_id, &push.relay) {
            (Some(text), _, _) => serde_json::from_str(text).map_err(|e| MessengerError::Invalid(format!("event: {e}")))?,
            (None, Some(id), Some(relay)) => match fetch::event(&self.store, relay, id).await? {
                Some(v) => v,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let raw = raw_event(json, push.relay.as_deref())?;
        if let Some(id) = &push.event_id {
            if raw.id.as_hex() != id {
                return Err(MessengerError::Invalid("the event is not the one the push named".into()));
            }
        }
        Ok(Some(raw))
    }

    /// Group events are signed by throwaway keys; the author's mark on
    /// them is what says "mine" to this device and to nobody else.
    fn written_by_me(&self, raw: &RawEvent) -> bool {
        let mark = raw.json["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_array())
            .filter(|t| t.first().and_then(|s| s.as_str()) == Some("vp"))
            .filter_map(|t| t.get(1).and_then(|s| s.as_str()))
            .next();
        match (mark, author_mark(&author_key(&self.keys), raw.pubkey.as_hex())) {
            (Some(m), Some(mine)) => m == mine,
            _ => false,
        }
    }

    async fn dm_notice(&self, dm: messenger_core::DmInbound, settings: &Settings, count: u32) -> Result<Outcome> {
        // A note between my devices or from a peer (a receipt, a reaction)
        // is for the app, whatever its type says; the one that ends a
        // ringing is for the phone.
        if dm.rumor_kind == KIND_PEER_NOTE_RUMOR {
            return self.call_signal(&dm).await;
        }
        if dm.rumor_kind != KIND_DM_RUMOR {
            return Ok(Outcome::Quiet { reason: Reason::NotAMessage });
        }
        if dm.sender == self.me {
            return Ok(Outcome::Quiet { reason: Reason::Own });
        }
        let peer = dm.sender.clone();
        // The chat it is of: the home one, or a private server's.
        let Some(chat) = self.chat_of(&dm, peer.clone()).await? else { return Ok(Outcome::Quiet { reason: Reason::NotForMe }) };
        let chat_id = chat.chat_id();
        // Other NIP-17 clients send bare text; read it as a text message.
        let envelope = Envelope::parse(&dm.content).unwrap_or_else(|_| Envelope::text(&dm.content));

        // What the app would do with this message, decided from the same rows.
        // A copy of something stored and shown was let in when it came; a row
        // stored hidden (a request held back until the old episode ends, or
        // one removed for me elsewhere) was never shown, so nothing is told.
        let relation = self.dm.load_relation(&chat).await?;
        // A key the network bans (`DmService::is_banned`) reads as blocked:
        // the app drops what it sends, so the phone tells nothing of it.
        if relation.blocked || self.dm.is_banned(&peer).await? {
            return Ok(Outcome::Quiet { reason: Reason::Blocked });
        }
        if envelope.t == T_CALL_INVITE {
            return self.call_notice(&chat, &envelope, dm.created_at.0, settings).await;
        }
        let row = messages::get(&self.store, dm.rumor_id.as_hex()).await?;
        if row.as_ref().is_some_and(|r| r.is_hidden) {
            return Ok(Outcome::Quiet { reason: Reason::NotForMe });
        }
        let stored = row.is_some();
        // The pinned bot of Veydan Cloud is approved beforehand: what it
        // writes is a message of its chat, never a request, and its block
        // was looked at above. Its signals are not heard.
        let from_bot = !chat.is_private() && self.dm.is_bot(&peer);
        // The protocol of groups is no message of the chat: the app hands it
        // to the groups before the gate of requests (`GroupService::on_dm`,
        // the block alone, looked at above), and so does this.
        let group = envelope.t.starts_with("group.");
        // The protocol of a group the network closes is not heard by the
        // app (`GroupService::on_dm`): no invitation, request or welcome
        // of it is told here either.
        if group {
            if let Some(group_id) = envelope.str_field("group_id") {
                if banned::group_contains(&self.store, group_id).await? {
                    return Ok(Outcome::Quiet { reason: Reason::Blocked });
                }
            }
        }
        if !(from_bot || group) {
            // The same gate as the app's, from the same facts: what the
            // message is (a short plain text without a link, or not), whom
            // I take messages from, and what came before it. A stranger's
            // first word is a request: the app puts it in the queue and
            // raises no notification for it, so neither does the phone; a
            // copy of a request already stored is the same request.
            let seen = messages::count_visible_incoming_since(&self.store, &chat_id, relation.request_floor).await?;
            let kind = match envelope.t.as_str() {
                T_TEXT => DmService::kind_of(messages::CT_TEXT, envelope.as_text(), envelope.format()),
                _ => InboundKind::Other,
            };
            let dm_from = self.dm.dm_settings().await?.dm_from;
            let dm_from = messenger_dm::DmFrom::parse(&dm_from).unwrap_or_default();
            match inbound_decision(&relation, !stored, seen, dm.created_at.0, kind, dm_from) {
                InboundDecision::Save if screen_mode(&relation) == ScreenMode::RequestReceived => {
                    return Ok(Outcome::Quiet { reason: Reason::Request })
                }
                // A stored text of somebody who is not my contact (one I
                // declined, one whose chat I deleted): the app told of it
                // when it came, if at all, and tells nothing of a copy.
                InboundDecision::Save if stored && relation.my_contact != messenger_dm::relationship::MyContact::Approved => {
                    return Ok(Outcome::Quiet { reason: Reason::NotForMe })
                }
                InboundDecision::Save => {}
                InboundDecision::SaveAsRequest => return Ok(Outcome::Quiet { reason: Reason::Request }),
                InboundDecision::Drop(_) => return Ok(Outcome::Quiet { reason: Reason::NotForMe }),
            }
        }
        let kind = ChatKind::Dm;

        // The private server of the chat, for its name in the title.
        let server = chat.server.clone();
        let (body, chat) = match envelope.t.as_str() {
            T_TEXT | T_MEDIA => (body_of(&envelope), Some(chat_id.clone())),
            // A card the app would drop is nothing to tell of.
            T_CONTACT if card_dropped(&envelope, &peer) => return Ok(Outcome::Quiet { reason: Reason::Invalid }),
            T_CONTACT => (body_of(&envelope), Some(chat_id.clone())),
            T_EDIT | T_DELETE | T_CONTROL => return Ok(Outcome::Quiet { reason: Reason::NotAMessage }),
            T_INVITE => {
                // As the app tells of it (`GroupService::on_invite`, one rule:
                // `invite_standing`): a well-formed invitation from a manager
                // by the log this device holds, or from my contact.
                let invite: wire::Invite = wire::dm_body(&envelope)?;
                if invite.check(SystemClock.now().secs()).is_err() {
                    return Ok(Outcome::Quiet { reason: Reason::Invalid });
                }
                let contact = relation.my_contact == messenger_dm::relationship::MyContact::Approved;
                if invite_standing_in(&self.store, &invite.group_id, &peer, contact).await? != InviteStanding::Vouched {
                    return Ok(Outcome::Quiet { reason: Reason::NotForMe });
                }
                (Some(Body::Invite { group_name: invite.shown_name() }), None)
            }
            T_JOIN_REQUEST => {
                let request: wire::JoinRequest = wire::dm_body(&envelope)?;
                let Some(group) = groups::get(&self.store, &request.group_id).await? else {
                    return Ok(Outcome::Quiet { reason: Reason::NotForMe });
                };
                (Some(Body::JoinRequest { group_name: group.name }), Some(groups::group_chat_id(&request.group_id)))
            }
            T_WELCOME => {
                let welcome: wire::Welcome = wire::dm_body(&envelope)?;
                let Some(group) = groups::get(&self.store, &welcome.group_id).await? else {
                    return Ok(Outcome::Quiet { reason: Reason::NotForMe });
                };
                (Some(Body::Welcome { group_name: group.name }), Some(groups::group_chat_id(&welcome.group_id)))
            }
            other if other.starts_with("group.") => return Ok(Outcome::Quiet { reason: Reason::NotAMessage }),
            // A card of the bot: the app words it by its type where it is
            // shown; nothing of its envelope is told here.
            _ if from_bot => (None, Some(chat_id.clone())),
            // Types from a newer app: shown by the sender's name, the app will say more.
            _ => (body_of(&envelope), Some(chat_id.clone())),
        };

        // A muted chat tells nothing: the chat of the message, the group a
        // request or a welcome is of, the person an invitation comes from.
        if chats::is_muted(&self.store, chat.as_deref().unwrap_or(&chat_id)).await? {
            return Ok(Outcome::Quiet { reason: Reason::Muted });
        }
        let (title, picture) = match self.dm.chat(&chat_id).await? {
            Some(view) => (view.title, view.picture),
            None => self.contacts.face_of(&peer).await?,
        };
        let title = on_server(&self.store, server.as_deref(), title).await?;
        Ok(Outcome::Show(Notice {
            kind,
            chat,
            sender: title.clone(),
            title,
            sender_key: peer.as_hex().to_string(),
            picture: https(picture),
            body: body.filter(|_| settings.content == Content::SenderText),
            hide_on_lockscreen: settings.lockscreen_hidden,
            count,
            muted: false,
        }))
    }

    /// Somebody calls (`call.invite`). The same gate as the app's: only a
    /// peer we both chose to talk with may ring this phone, as a ring tells
    /// that the device is alive. A new offer inside a call (`restart`) is a
    /// signal for the app. An invitation older than its life is a missed
    /// call (the app's to show), and a call the app has on record as
    /// answered or over (it was up, or caught up since) rings nothing
    /// either: a push comes late as often as not, and a ring for a call
    /// that is over is the "empty" notification of a phone. What the phone
    /// rings with is who calls, by the chat's name (nobody under "no
    /// content"); the app shows the rest.
    async fn call_notice(&self, chat: &DmPeer, envelope: &Envelope, created_at: i64, settings: &Settings) -> Result<Outcome> {
        if envelope.fields.get("restart").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            return Ok(Outcome::Quiet { reason: Reason::NotAMessage });
        }
        let call_id = envelope.str_field("call_id").filter(|id| is_call_id(id));
        let media = envelope.str_field("media").filter(|m| matches!(*m, "audio" | "video"));
        let (Some(call_id), Some(media)) = (call_id, media) else {
            return Ok(Outcome::Quiet { reason: Reason::Invalid });
        };
        let peer = &chat.key;
        if !self.dm.calls_allowed(chat).await? {
            return Ok(Outcome::Quiet { reason: Reason::NotForMe });
        }
        let now = SystemClock.now().secs();
        let (created_at, expires_at) = invite_times(created_at, now);
        if invite_expired(expires_at, now) {
            return Ok(Outcome::Quiet { reason: Reason::Expired });
        }
        if calls::get(&self.store, call_id).await?.is_some_and(|row| call_over(&row)) {
            return Ok(Outcome::Quiet { reason: Reason::Over });
        }
        let chat_id = chat.chat_id();
        let (name, picture) = if settings.content == Content::None {
            (String::new(), None)
        } else {
            let (name, picture) = match self.dm.chat(&chat_id).await? {
                Some(view) => (view.title, view.picture),
                None => self.contacts.face_of(peer).await?,
            };
            (on_server(&self.store, chat.server(), name).await?, picture)
        };
        Ok(Outcome::Call(CallNotice {
            call_id: call_id.to_string(),
            media: media.to_string(),
            name,
            peer_key: peer.as_hex().to_string(),
            picture: https(picture),
            created_at,
            expires_at,
            hide_on_lockscreen: settings.lockscreen_hidden,
        }))
    }

    async fn group_notice(
        &self,
        group_id: &str,
        key: &messenger_groups::GroupKey,
        ciphertext: &str,
        settings: &Settings,
        count: u32,
    ) -> Result<Outcome> {
        let Some(group) = groups::get(&self.store, group_id).await? else {
            return Ok(Outcome::Quiet { reason: Reason::NotForMe });
        };
        if group.membership != MEMBERSHIP_JOINED {
            return Ok(Outcome::Quiet { reason: Reason::NotForMe });
        }
        // The key is one this phone has, and what came does not open with
        // it or is not signed by its author: not a message of the group,
        // whoever sent it. Nothing is shown for it.
        let message = match wire::open(group_id, key, ciphertext) {
            Ok(Opened::Message(m)) => m,
            Ok(Opened::Op { .. } | Opened::Chain(_)) => return Ok(Outcome::Quiet { reason: Reason::NotAMessage }),
            Err(_) => return Ok(Outcome::Quiet { reason: Reason::Invalid }),
        };
        if message.author == self.me {
            return Ok(Outcome::Quiet { reason: Reason::Own });
        }
        // What a key the network bans writes in a group is hidden by the
        // app and wakes nobody; neither does the phone.
        if self.dm.is_banned(&message.author).await? {
            return Ok(Outcome::Quiet { reason: Reason::Blocked });
        }
        let envelope = Envelope::parse(&message.content).unwrap_or_else(|_| Envelope::text(&message.content));
        let body = match envelope.t.as_str() {
            T_TEXT | T_MEDIA => body_of(&envelope),
            T_CONTACT if card_dropped(&envelope, &message.author) => return Ok(Outcome::Quiet { reason: Reason::Invalid }),
            T_CONTACT => body_of(&envelope),
            T_EDIT | T_DELETE => return Ok(Outcome::Quiet { reason: Reason::NotAMessage }),
            _ => return Ok(Outcome::Quiet { reason: Reason::NotAMessage }),
        };
        let chat = groups::group_chat_id(group_id);
        if chats::is_muted(&self.store, &chat).await? {
            return Ok(Outcome::Quiet { reason: Reason::Muted });
        }
        let (sender, picture) = self.contacts.face_of(&message.author).await?;
        Ok(Outcome::Show(Notice {
            kind: ChatKind::Group,
            chat: Some(chat),
            title: group.name,
            sender,
            sender_key: message.author.as_hex().to_string(),
            picture: https(picture),
            body: body.filter(|_| settings.content == Content::SenderText),
            hide_on_lockscreen: settings.lockscreen_hidden,
            count,
            muted: false,
        }))
    }
}

/// How long an invitation to a call is good for, from the time inside its
/// rumor: `messenger_calls::signal::INVITE_TTL_SECS`, spelled here again
/// because this crate stays free of the core of calls (a test of this
/// crate, `tests/describe.rs`, keeps the two the same).
pub const CALL_INVITE_TTL_SECS: i64 = 45;

/// When the invitation was made and until when it is good, as the core
/// judges them (`messenger_calls::service`, on an invite): the time inside
/// the rumor, and never later than `now`, so that a clock ahead of mine
/// makes no call of the future and no longer ring.
pub fn invite_times(created_at: i64, now: i64) -> (i64, i64) {
    let at = created_at.min(now);
    (at, at.saturating_add(CALL_INVITE_TTL_SECS))
}

/// Whether an invitation good until `expires_at` is past at `now`: the
/// core rings while `now - created_at <= INVITE_TTL_SECS`
/// (`messenger_calls::service`), so the last second is still a ring.
pub fn invite_expired(expires_at: i64, now: i64) -> bool {
    expires_at < now
}

/// Whether the app's record of a call says it is answered or over: it was
/// taken (here or on another device), declined, missed, busy, ended or
/// failed. Open, with nothing of the kind, while the app rings for it or
/// never heard of its end.
pub fn call_over(row: &calls::CallRow) -> bool {
    row.answered_at.is_some() || row.ended_at.is_some() || row.outcome.is_some()
}

/// A call id as the core of calls makes it: 16 random bytes, hex.
/// The name of a private chat names its server too («Alice · S1»): the
/// home chat with the same person is called the same, and a notification
/// must tell the two apart (internal/messenger-wire.md, «Частный чат»). The
/// server goes by its name, else by its relay's host; a home chat, an empty
/// name (no content) and a server this device has not are left as they are.
async fn on_server(store: &Store, server: Option<&str>, title: String) -> Result<String> {
    let Some(id) = server else { return Ok(title) };
    if title.is_empty() {
        return Ok(title);
    }
    let Some(server) = servers::get(store, id).await?.filter(|s| s.is_private()) else { return Ok(title) };
    let name = server
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| host_of(&server.relay_url));
    Ok(format!("{title} · {name}"))
}

/// `wss://relay.s1.example/x` → `relay.s1.example`.
fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_string()
}

fn is_call_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Whether the app drops this card when it stores the message
/// (`messenger_dm::cards::received_card`), as it does a card without a
/// valid key.
fn card_dropped(envelope: &Envelope, author: &PubKey) -> bool {
    messenger_dm::cards::received_card(envelope, author.as_hex()).is_none()
}

/// A signed event as JSON, checked as far as its shape goes; the
/// signature is checked where the event is classified.
fn raw_event(json: serde_json::Value, relay: Option<&str>) -> Result<RawEvent> {
    let bad = |what: &str| MessengerError::Invalid(format!("event: {what}"));
    let id = json["id"].as_str().and_then(messenger_core::EventId::parse).ok_or_else(|| bad("id"))?;
    let pubkey = json["pubkey"].as_str().and_then(PubKey::parse).ok_or_else(|| bad("pubkey"))?;
    let kind = json["kind"].as_u64().and_then(|k| u16::try_from(k).ok()).ok_or_else(|| bad("kind"))?;
    let created_at = json["created_at"].as_i64().ok_or_else(|| bad("created_at"))?;
    let url = relay.and_then(RelayUrl::parse).unwrap_or_else(|| RelayUrl::parse("wss://push.invalid").expect("a fixed url"));
    Ok(RawEvent { id, kind, pubkey, created_at: Timestamp(created_at), json, source: EventSource::Relay { url } })
}

/// What can be said before the event is opened, or when it cannot be, and
/// whether the group the push names is muted. Of a direct chat nothing is
/// known before the event is opened: who wrote is inside it.
async fn plain(store: &Store, push: &PushData) -> Result<(Plain, bool)> {
    let (kind, chat, title, muted) = match (push.kind, &push.group_id) {
        (PushKind::Group, Some(id)) => {
            let chat = groups::group_chat_id(id);
            let group = groups::get(store, id).await?;
            let muted = chats::is_muted(store, &chat).await?;
            (ChatKind::Group, Some(chat), group.map(|g| g.name), muted)
        }
        _ => (ChatKind::Dm, None, None, false),
    };
    Ok((Plain { kind, chat, title, count: push.count, waits: false }, muted))
}

/// "Something came", unless it came in a muted group.
fn told_plain((plain, muted): (Plain, bool)) -> Outcome {
    if muted {
        Outcome::Quiet { reason: Reason::Muted }
    } else {
        Outcome::Plain(plain)
    }
}

/// Pictures come from profiles anyone can write: only https addresses are
/// passed on, as the app itself shows no others.
pub(crate) fn https(picture: Option<String>) -> Option<String> {
    picture.filter(|p| p.starts_with("https://") && p.len() <= 2048)
}

/// The outside of `raw` says it ends a ringing (`["call", "0"]`,
/// `messenger_dm::wrap::Wake::CallEnd`), read as the push server reads it
/// (the first tag `call`; `vpush-server::pipeline::classify::call_mark`).
/// The server marks such a push as a call, as it does an invitation: on
/// a device whose keys do not open the wrap (no secret of the account, or
/// one to be confirmed) the end of every call would otherwise be told as
/// «something came» (row 152 of internal/pq-plan.md). Anyone may put the
/// tag on a wrap: what it hides is a wrap the device could not read
/// anyway, and the app takes it when it runs.
fn ends_a_ringing(raw: &RawEvent) -> bool {
    let Some(tags) = raw.json.get("tags").and_then(|t| t.as_array()) else {
        return false;
    };
    // The value of the first `call` tag that has one: a tag of the name
    // alone is skipped, as `values` of vpush skips it.
    let first = tags
        .iter()
        .filter_map(|t| t.as_array())
        .find_map(|t| match t.as_slice() {
            [name, value, ..] if name.as_str() == Some(messenger_dm::wrap::CALL_TAG) => {
                Some(value.as_str())
            }
            _ => None,
        });
    first.flatten() == Some(messenger_dm::wrap::CALL_END)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mark of an end is read as vpush reads it: the first `call` tag
    /// that has a value; a tag of the name alone is skipped.
    #[test]
    fn the_end_of_a_ringing_is_the_first_call_tag_with_a_value() {
        let raw = |tags: serde_json::Value| RawEvent {
            id: messenger_core::EventId::parse(&"ab".repeat(32)).unwrap(),
            kind: 1059,
            pubkey: PubKey::parse(&"cd".repeat(32)).unwrap(),
            created_at: Timestamp(1_000),
            json: serde_json::json!({ "tags": tags }),
            source: EventSource::Archive,
        };
        assert!(ends_a_ringing(&raw(serde_json::json!([
            ["p", "x"],
            ["call", "0"]
        ]))));
        assert!(
            ends_a_ringing(&raw(serde_json::json!([["call"], ["call", "0"]]))),
            "a tag without a value is skipped"
        );
        assert!(
            !ends_a_ringing(&raw(serde_json::json!([["call", "1"], ["call", "0"]]))),
            "the first value is the mark"
        );
        assert!(!ends_a_ringing(&raw(serde_json::json!([["call"]]))));
        assert!(!ends_a_ringing(&raw(serde_json::json!([["silent", "1"]]))));
        assert!(!ends_a_ringing(&raw(serde_json::json!({}))));
    }

    /// An invitation from a clock ahead of mine is good for 45 s from
    /// now, not from its time: the phone would otherwise ring on from a
    /// push for as long as the limit of a ringing allows, while the app
    /// treats the same invitation as 45 s old at most.
    #[test]
    fn an_invitation_from_the_future_is_good_for_its_life_from_now() {
        assert_eq!(invite_times(1_000, 1_010), (1_000, 1_045));
        assert_eq!(invite_times(1_600, 1_010), (1_010, 1_055));
        assert_eq!(invite_times(i64::MAX, 1_010), (1_010, 1_055));
    }

    /// The last second of an invitation still rings, as in the core; the
    /// one after is a missed call.
    #[test]
    fn an_invitation_expires_after_its_last_second() {
        let (_, expires_at) = invite_times(1_000, 1_000);
        assert!(!invite_expired(expires_at, 1_045));
        assert!(invite_expired(expires_at, 1_046));
    }

    #[test]
    fn a_call_on_record_is_over_once_answered_ended_or_judged() {
        let open = calls::CallRow {
            call_id: "c".into(),
            chat_id: "dm:x".into(),
            peer: "x".into(),
            direction: "in".into(),
            media: "audio".into(),
            started_at: 1,
            answered_at: None,
            ended_at: None,
            outcome: None,
            via_relay: false,
        };
        assert!(!call_over(&open));
        assert!(call_over(&calls::CallRow { answered_at: Some(2), ..open.clone() }));
        assert!(call_over(&calls::CallRow { ended_at: Some(2), ..open.clone() }));
        assert!(call_over(&calls::CallRow { outcome: Some("missed".into()), ..open.clone() }));
    }

    /// A private chat is told apart from the home chat with the same
    /// person by its server: its name, else the host of its relay.
    #[tokio::test]
    async fn the_title_of_a_private_chat_names_its_server() {
        let store = Store::open_in_memory().await.unwrap();
        let row = |url: &str, name: Option<&str>| servers::ServerRow {
            id: String::new(),
            kind: servers::KIND_PRIVATE.into(),
            name: name.map(str::to_string),
            relay_url: url.into(),
            relay_key: None,
            media_url: None,
            call_node: None,
            push_mode: servers::PUSH_OFF.into(),
            source: None,
            added_at: 0,
            access: "open".into(),
        };
        let named = servers::put_private(&store, &row("wss://relay.s1.example", Some(" S1 "))).await.unwrap();
        let bare = servers::put_private(&store, &row("wss://relay.s2.example/", None)).await.unwrap();
        let title = |server: Option<String>, t: &str| {
            let store = store.clone();
            let t = t.to_string();
            async move { on_server(&store, server.as_deref(), t).await.unwrap() }
        };
        assert_eq!(title(None, "Alice").await, "Alice", "the home chat");
        assert_eq!(title(Some(named.clone()), "Alice").await, "Alice · S1");
        assert_eq!(title(Some(bare), "Alice").await, "Alice · relay.s2.example");
        assert_eq!(title(Some(named), "").await, "", "no content: no name either");
        assert_eq!(title(Some("0123456789abcdef".into()), "Alice").await, "Alice", "a server this device has not");
    }
}
