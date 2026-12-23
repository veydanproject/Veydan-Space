// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The one object a host embeds.
//!
//! `MessengerRuntime::start(config, secret_store)` opens the store, the
//! identity service and the relay pool, and starts a session (ingress loop
//! and outbox pump) as soon as signing keys are available. The host only ever
//! talks to this type: the Tauri adapter today, a standalone app or the
//! `messenger-cli` tomorrow. Nothing here knows about Tauri.

pub mod addr;
pub mod archive;
pub mod private;
pub mod media;
pub mod notify;

/// Region used when the stored one cannot be read.
pub(crate) const REGION_FALLBACK: &str = "default";
pub mod avatars;
mod banned;
/// A report of a bug to the project, with the diagnosis of the network
/// when it is attached.
pub mod bug;
pub mod dm_history;
/// The unsent text of each conversation, on this device only.
pub mod drafts;
pub mod bindings;
pub mod call_nodes;
pub mod calls;
pub mod cards;
pub mod forward;
pub mod groups;
pub mod link;
pub mod meta;
pub mod links;
/// The facade of moderation: requests of strangers, whom I take messages
/// from, the moderation of groups, the invitations.
pub mod moderation;
/// The buttons of a bot: a press of mine.
pub mod keyboards;
pub mod net;
pub mod preview;
pub mod presence;
pub mod privacy;
/// The post-quantum key record of an account: mine published, the others' kept.
pub mod pqaccount;
pub mod pqkeys;
pub mod pqsafety;
pub mod push;
pub mod reactions;
pub mod receipts;
pub mod relations;
pub mod relays;
/// A copy of a message queued under NIP-44, sealed anew before it leaves.
mod reseal;
/// A report of a person to the moderators of the project, with the proofs
/// of the messages it attaches (messenger-evidence).
pub mod report;
/// The search of the conversation, in a chat and across the chats.
pub mod search;
mod scopes;
pub mod servers;
pub mod session;
pub mod shared;
/// The linking of devices on the relays of the project: keys that are not the session's.
pub mod tempkey;
/// How wide I made the panes of the app, the same on every computer of mine.
pub mod ui_prefs;
mod video;
/// The service notes of the module `cloud` to a contact (messenger-wire.md §3).
pub mod cloudnotes;

use messenger_core::outbound::WireEvent;
use messenger_core::traits::{RelayState, SystemClock, UiEvent};
use messenger_contacts::{ContactService, MetaHandler, Nip05Service, ProfileService, ReqwestFetcher};
use messenger_core::{Clock, EventId, MessengerConfig, MessengerError, Outbound, PubKey, Result, SecretStore, SubId, TextFormat, Transport};
use messenger_dm::{Action, DmHandler, DmRoutesHandler, DmService, Prepared};
use messenger_identity::IdentityService;
use messenger_media::{MediaService, Recovered};
use messenger_ingress::{filters, Dispatcher, Fanout, Outbox};
use messenger_store::{settings, Store};
use nostr::key::Keys;
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use session::Session;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

pub use messenger_dm::{
    Action as DmAction, ChatView, MessageView, ReactionView, RelationView, UI_EVENT_CHAT_READ, UI_EVENT_CHAT_RECEIPT,
    UI_EVENT_CONTACT_PRIVATE_UPDATED, UI_EVENT_EMOJI_UPDATED, UI_EVENT_OWN_PRIVATE_UPDATED, UI_EVENT_UI_PREFS_UPDATED,
};
pub use forward::{ForwardResult, ForwardSkip, MAX_FORWARD_MESSAGES, MAX_FORWARD_TARGETS};
pub use media::{passive, PhotoPlan, PhotoQuality, PickedView, Poster, Recording};
pub use avatars::{AvatarPreview, UI_EVENT_AVATAR_READY};
pub use cards::{ContactPrivateView, OwnPrivateView};
pub use messenger_avatar::CropRect;
pub use messenger_contacts::{CardView, SocialLink, SocialPlatform, SocialView};
pub use messenger_richtext::{Color as BioColor, Span, Style as BioStyle};
pub use messenger_media::{MediaKind, MediaServerInput, MediaServerView, Paused, Progress as TransferProgress, TransferStage, TransferView};

pub use messenger_contacts::book::{parse_key, ContactPatch};
pub use messenger_contacts::{BotCommand, ContactView, ProfileInput, ProfileView};
pub use messenger_identity::{error_code as identity_error_code, CreatedIdentity, Identity};
pub use messenger_groups::{GroupKind, GroupView, InviteView, JoinRequestView, KeyView as GroupKeyView, MemberView, OpBody as GroupOp, Role as GroupRole};
pub use links::{LinkView, PrivateServerView, ServerAccess, ServerPreview};
pub use calls::{CallBackends, RegistrySource};
pub use call_nodes::{CallNodeClass, CallNodeHealth, CallNodeInfo, CallNodeSource, CallNodesView, CallTrust};
pub use calls::{
    CallDirection, CallEnded, CallIncoming, CallLimits, CallLogEntry, CallLogKind, CallMedia, CallNodeInput, CallNodeView, CallOutcome, CallPhase,
    CallState, CallStats, CallVia, CallView, GroupCallAnnounced, GroupCallEnded, GroupCallLevel, GroupCallPhase,
    GroupCallState, GroupCallView, GroupParticipant, MediaEngine, ReconnectReason, RelayPolicy, UI_EVENT_CALL_ENDED,
    UI_EVENT_CALL_INCOMING, UI_EVENT_CALL_STATE, UI_EVENT_GROUP_CALL_ENDED, UI_EVENT_GROUP_CALL_LEVEL,
    UI_EVENT_GROUP_CALL_STARTED, UI_EVENT_GROUP_CALL_STATE,
};
pub use privacy::PrivacySettings;
pub use pqkeys::{PqKeyChange, PqState, UI_EVENT_PQ_KEY_CHANGED, UI_EVENT_PQ_PEER_KEY, UI_EVENT_PQ_STATE};
pub use pqaccount::UI_EVENT_PQ_COPIES;
pub use pqsafety::{PqPeer, PqPeerKey, PqWay, UI_EVENT_PQ_VERIFIED};
/// The post-quantum key of an account, as `pq_key_of` gives it.
pub use veydan_pq::KemPublicKey;
/// The gift wrap of the messenger, for a host that lends its keys to a
/// builder of wraps outside it (`pq_keyring`, `messenger_giftwrap::PqKeyring`).
pub use messenger_giftwrap as giftwrap;
pub use moderation::{
    BlockedView, DmSettings, GroupModSettings, InvitePreset, InviteStatus, InviteView as DmInviteView, LogEntry, LogPage, ModAction,
    QueueFilter, QueueItem, QueuePage, RequestAction, RequestView, RequestsPage, Schedule, UI_EVENT_DM_INVITE_PAUSED,
    UI_EVENT_DM_REQUEST,
};
pub use messenger_presence::PresenceView;
pub use messenger_preview::Preview as LinkPreview;
pub use relays::{ManifestCheck, ManifestInfo, RelayService, RelayView, ServersMode};
pub use servers::ManifestRemote;
pub use messenger_transport::{Manifest, ManifestFetcher};
/// The manifest built into the app, the key that signs the others and the
/// places they are published: the host's shell reads the update the
/// network asks for from the manifest in use (`RelayService::manifest_in_use_signed`).
pub use messenger_transport::{EMBEDDED_MANIFEST_JSON, MANIFEST_URLS, PROJECT_MANIFEST_PUBKEY};
/// What `manifest-sign` checks of the update the network asks for.
pub use messenger_transport::manifest::{check_released, parse_released};
pub use shared::{SharedCounts, SharedSection};
pub use dm_history::DmHistoryPage;
pub use drafts::DraftView;
pub use search::{Backfilled, ChatHit, ChatSearchResult, SearchCursor, SearchPage};

/// Facts for the host's status screen. Never contains secrets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeStatus {
    /// Messenger crate version (not the host application version).
    pub version: String,
    pub data_dir: String,
    pub schema_version: i64,
    pub secrets_unlocked: bool,
    pub identity_present: bool,
    /// Whether a session (signer + ingress loop) is running.
    pub session_active: bool,
    pub relays_total: usize,
    pub relays_connected: usize,
    pub silent_mode: bool,
    /// What the app shows about its connection: a promise that is taken
    /// back only after a while without relays (`link`).
    pub link: link::LinkState,
    pub manifest_serial: Option<u64>,
    pub region: String,
    /// Whose servers are used; `None` until the user chooses.
    pub servers_mode: Option<ServersMode>,
    pub ingress: IngressCounters,
    pub outbox_pending: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IngressCounters {
    pub received: u64,
    pub duplicates: u64,
    pub dispatched: u64,
    pub dm: u64,
    pub ignored: u64,
}

pub struct MessengerRuntime {
    config: MessengerConfig,
    store: Store,
    secrets: Arc<dyn SecretStore>,
    identity: Arc<IdentityService>,
    relays: Arc<RelayService>,
    profiles: ProfileService,
    contacts: ContactService,
    nip05: Nip05Service,
    dm: DmService,
    media: MediaService,
    previews: preview::LinkPreviews,
    group_driver: groups::GroupsDriver,
    group_signals: tokio::task::JoinHandle<()>,
    /// Ends the calls of a private server removed (`calls::follow_servers`).
    calls_follow: tokio::task::JoinHandle<()>,
    outbox: Outbox,
    dispatcher: Arc<Dispatcher>,
    ui: broadcast::Sender<UiEvent>,
    session: Mutex<Option<Session>>,
    manifest_remote: std::sync::RwLock<ManifestRemote>,
    net: net::NetService,
    link: link::LinkWatch,
    /// Whose profiles and inbox relays are followed (`crate::meta`).
    meta: meta::MetaFollow,
    /// Presence: whom to tell my key, whom to watch, when to beat.
    presence: Arc<presence::PresenceDriver>,
    /// My avatar and those of others (`crate::avatars`).
    avatars: avatars::Avatars,
    /// Photos made smaller at once (`media::PHOTO_SLOTS`): each takes a
    /// decoded picture in memory.
    photo_slots: Arc<tokio::sync::Semaphore>,
    /// Uploads in the preparing stage now (`media::Preparing`).
    preparing: media::Preparing,
    /// Videos written anew before their upload (`crate::video`).
    videos: video::Videos,
    /// Calls: the service of the core and what serves it (`crate::calls`).
    calls: calls::CallsDriver,
    /// Group calls: the other service of the core, over the same engine.
    group_calls: calls::GroupCallsDriver,
    /// Reports to the moderators: the rate of this device, one round of
    /// retries at a time (`crate::report`).
    reports: report::Reports,
    /// Reports of a bug: their own rate and rounds (`crate::bug`).
    bugs: bug::Bugs,
    /// «Load earlier» in a direct chat: one ask per server at a time (`crate::dm_history`).
    dm_history_state: dm_history::DmHistoryState,
    /// One writer of the index of the search at a time: the run of the
    /// start and one asked for (`search_backfill`).
    search_backfill: Arc<tokio::sync::Mutex<()>>,
    /// The archive of the conversation (`crate::archive`).
    archive: Arc<archive::ArchiveBridge>,
    /// The post-quantum key records: mine and the others' (`crate::pqkeys`).
    pq: Arc<pqkeys::PqKeys>,
    /// The last bundle of the push handler was made while the secret of
    /// the account did not read (`notify_bundle`): its fingerprint looks
    /// whether it reads now (`notify_fingerprint`).
    notify_waits: std::sync::atomic::AtomicBool,
}

/// Where the inbox list this device published last is kept, by the
/// server (`scopes::sub_id`): `<pubkey hex>|<its relays, sorted, joined
/// with commas>`.
pub(crate) const KEY_INBOX_PUBLISHED: &str = "dm.relays_published";

/// The inbox list (kind 10050) of the relays of `server` (`None`: the home
/// set) of this device, to them: published only when the set changed,
/// unless `force` (`MessengerRuntime::publish_dm_relays`).
pub(crate) async fn publish_inbox_list(
    store: &Store,
    relays: &RelayService,
    outbox: &Outbox,
    keys: &Keys,
    server: Option<&str>,
    force: bool,
) -> Result<()> {
    // The home set's under the key it always had.
    let key = scopes::sub_id(KEY_INBOX_PUBLISHED, server);
    let mut urls: Vec<String> = relays.enabled_of(server).await?.into_iter().filter(|r| r.read).map(|r| r.url).collect();
    urls.sort();
    let fingerprint = format!("{}|{}", keys.public_key().to_hex(), urls.join(","));
    if urls.is_empty() || (!force && settings::get(store, &key).await?.as_deref() == Some(fingerprint.as_str())) {
        return Ok(());
    }
    let mut builder = EventBuilder::new(Kind::InboxRelays, "");
    for u in &urls {
        builder = builder.tag(Tag::parse(["relay", u.as_str()]).map_err(|e| MessengerError::Invalid(e.to_string()))?);
    }
    let event = builder.finalize(keys).map_err(|e| MessengerError::Crypto(e.to_string()))?;
    let event = WireEvent {
        id: EventId::parse(&event.id.to_hex()).expect("event id is hex"),
        json: serde_json::to_value(&event)?,
    };
    let out = match server {
        None => Outbound::PublishOwn { event },
        Some(_) => Outbound::PublishScoped { scope: scopes::of_server(server), event },
    };
    outbox.enqueue(out).await?;
    settings::set(store, &key, &fingerprint).await?;
    Ok(())
}

impl MessengerRuntime {
    /// The runtime with the media engine of this build (`calls::default_engine`),
    /// or without one in a build that has none.
    pub async fn start(config: MessengerConfig, secrets: Arc<dyn SecretStore>) -> Result<Self> {
        Self::start_inner(config, secrets, CallBackends::of_build(), None).await
    }

    /// `start`, with the platform's codecs that write a video anew at its
    /// level (messenger-media `video`) given before the session starts:
    /// the uploads the end of the last run interrupted, taken up as the
    /// session starts, are prepared with them too. A host that has them
    /// starts the runtime so; `set_video_transcoder` changes them later.
    pub async fn start_with_transcoder(
        config: MessengerConfig,
        secrets: Arc<dyn SecretStore>,
        transcoder: Option<Arc<dyn media::VideoTranscoder>>,
    ) -> Result<Self> {
        Self::start_inner(config, secrets, CallBackends::of_build(), transcoder).await
    }

    /// The runtime with the media engine the host gives: the CLI pushes
    /// its sound through one, the tests take the fake of the testkit.
    pub async fn start_with_engine(config: MessengerConfig, secrets: Arc<dyn SecretStore>, engine: Arc<dyn MediaEngine>) -> Result<Self> {
        Self::start_inner(config, secrets, CallBackends::with_engine(Some(engine)), None).await
    }

    /// The runtime with everything its calls are made with given by the
    /// host: the engine, the client of the nodes, the client of their
    /// rooms (the tests take the fakes of the testkit for all three).
    pub async fn start_with_backends(config: MessengerConfig, secrets: Arc<dyn SecretStore>, backends: CallBackends) -> Result<Self> {
        Self::start_inner(config, secrets, backends, None).await
    }

    async fn start_inner(
        config: MessengerConfig,
        secrets: Arc<dyn SecretStore>,
        backends: CallBackends,
        transcoder: Option<Arc<dyn media::VideoTranscoder>>,
    ) -> Result<Self> {
        messenger_transport::ensure_crypto_provider();
        let store = Store::open(&config).await?;
        let identity = Arc::new(IdentityService::new(store.clone(), secrets.clone()));
        // Installs from before the choice existed keep the project's servers.
        if settings::get(&store, relays::KEY_MODE).await?.is_none() && identity.get().await?.is_some() {
            settings::set(&store, relays::KEY_MODE, "veydan").await?;
        }
        // The bridge: a new install starts on `auto`, written now so that the
        // identity made later does not read as an install from before; an
        // install from before the default changed keeps `off` until the user
        // chooses. A choice already made is never touched.
        if settings::get(&store, net::KEY_MODE).await?.is_none() {
            let mode = if identity.get().await?.is_some() { net::NetMode::Off } else { net::NetMode::Auto };
            settings::set(&store, net::KEY_MODE, mode.as_str()).await?;
        }
        let signer = load_signer(&identity).await;
        // Before any connection is made: the way to the servers the app was
        // using when it last ran.
        let net = net::NetService::init(store.clone()).await?;
        let relays = Arc::new(RelayService::init(store.clone(), signer.clone()).await?);
        if let Err(e) = net.apply(&relays).await {
            eprintln!("messenger net: the way to the servers was not set: {e}");
        }
        let media = MediaService::new(store.clone(), secrets.clone(), config.data_dir())?;
        // Another process with this data folder (the CLI beside the app) may
        // be sending: every upload pauses but those it may run.
        let under_way = match media.recover().await? {
            Recovered::Alone(_) => Vec::new(),
            Recovered::Beside(under_way) => under_way,
        };
        messenger_store::messages::pause_uploading_except(&store, &under_way).await?;
        let outbox = Outbox::new(store.clone(), Arc::new(SystemClock));
        let profiles = ProfileService::new(store.clone());
        let contacts = ContactService::new(store.clone(), profiles.clone());
        let nip05 = Nip05Service::new(Arc::new(ReqwestFetcher::new()));
        // The DM service knows the pinned bot of Veydan Cloud: its messages
        // and cards land in its chat without a request (`DmService::with_bot`).
        let dm = DmService::new(store.clone(), contacts.clone(), profiles.clone(), Arc::new(SystemClock))
            .with_bot(config.bot_pubkey.as_deref());
        let group_service =
            messenger_groups::GroupService::new(store.clone(), secrets.clone(), Arc::new(SystemClock), dm.clone());
        let (signals, signals_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ui, _) = broadcast::channel(256);
        let CallBackends { engine, nodes, rooms, registry } = backends;
        let calls = calls::CallsDriver::new(
            store.clone(),
            dm.clone(),
            engine.clone(),
            nodes.clone(),
            outbox.clone(),
            ui.clone(),
            secrets.clone(),
            registry,
        );
        let group_calls = calls::GroupCallsDriver::new(
            store.clone(),
            dm.clone(),
            group_service.clone(),
            engine,
            calls.servers(),
            nodes,
            rooms,
            outbox.clone(),
            ui.clone(),
        );
        // A call between two that rings in during a group call is told so.
        calls.link_group_calls(group_calls.service.clone());
        // The calls of a private server removed by the snapshot end with it.
        let calls_follow = tokio::spawn(calls::follow_servers(
            store.clone(),
            calls.service.clone(),
            group_calls.service.clone(),
            ui.subscribe(),
        ));
        // The chain of the DM handlers: GroupDmHandler → CallDmHandler → DmHandler.
        // My focus keys, put in by the presence driver, opened with by the handler.
        let focus_keys = messenger_presence::FocusSlot::default();
        let pq = Arc::new(pqkeys::PqKeys::new(store.clone(), identity.clone(), relays.clone(), outbox.clone(), ui.clone()));
        // The protection turns on by itself where the host said so (the
        // app; internal/pq-plan.md, decision D27).
        pq.auto.set(config.pq_auto);
        // Every wrap the services build from here on is sealed by what this
        // device knows of the post-quantum keys (`pqkeys::Directory`): the
        // DM service and all its clones (groups, calls) share the directory.
        dm.set_pq(Arc::new(pqkeys::Directory(pq.clone())));
        // And a copy of a message that waits in the queue under NIP-44 is
        // sealed anew before it leaves, once the key of its receiver is
        // here (`DmService::reseal_queued`).
        outbox.set_reseal(Arc::new(reseal::DmReseal(dm.clone())));
        // The keys of private groups are sealed to the post-quantum keys
        // of their holders (`messenger_groups::pq`).
        group_service.set_pq(Some(Arc::new(groups::GroupPqBridge::new(pq.clone(), identity.clone()))));
        let dispatcher = Arc::new(
            Dispatcher::new()
                .with_dm(Arc::new(messenger_groups::GroupDmHandler::new(
                    group_service.clone(),
                    signals.clone(),
                    calls.handler(Arc::new(DmHandler::new(dm.clone()))),
                )))
                .with_group(Arc::new(messenger_groups::GroupHandler::new(group_service.clone(), signals.clone())))
                .with_meta(Arc::new(Fanout::new(vec![
                    Arc::new(MetaHandler::new(profiles.clone(), contacts.clone())),
                    Arc::new(DmRoutesHandler::new(store.clone())),
                    Arc::new(messenger_presence::PresenceHandler::new(store.clone())),
                    Arc::new(messenger_presence::FocusHandler::new(store.clone(), focus_keys.clone())),
                    Arc::new(relations::RelationsHandler::new(dm.clone())),
                    Arc::new(pqkeys::PqKeysHandler::new(pq.clone())),
                    // After the one that keeps the record: the groups
                    // look at the cache.
                    Arc::new(messenger_groups::GroupPqKeyHandler::new(signals)),
                ]))),
        );
        let previews = preview::LinkPreviews::new(
            store.clone(),
            relays.clone(),
            messenger_preview::PreviewService::new(Arc::new(messenger_preview::ReqwestFetcher::new()?)),
            Arc::new(SystemClock),
        );
        let avatars = avatars::Avatars::new(
            store.clone(),
            media.clone(),
            profiles.clone(),
            outbox.clone(),
            ui.clone(),
            Arc::new(SystemClock),
            Arc::new(avatars::HttpAvatarNet::new()?),
            config.avatars_dir(),
        );
        // The archive of the conversation, installed later by the host
        // (`set_archive`); wired into every session from the first.
        let archive = Arc::new(archive::ArchiveBridge::new(store.clone(), pq.slot()));
        let group_driver =
            groups::GroupsDriver::new(group_service, store.clone(), relays.clone(), outbox.clone(), ui.clone(), archive.clone());
        let group_signals = tokio::spawn(group_driver.clone().run(signals_rx));
        let presence = Arc::new(presence::PresenceDriver::new(
            store.clone(),
            dm.clone(),
            contacts.clone(),
            outbox.clone(),
            focus_keys,
            pqkeys::ownform::FormSlot::default(),
        ));
        let meta = meta::MetaFollow::new(contacts.clone(), dm.clone(), relays.clone(), pq.followed());
        let rt = Self {
            config,
            store,
            secrets,
            identity,
            relays,
            profiles,
            contacts,
            nip05,
            dm,
            media,
            previews,
            group_driver,
            group_signals,
            calls_follow,
            outbox,
            dispatcher,
            ui,
            session: Mutex::new(None),
            manifest_remote: std::sync::RwLock::new(ManifestRemote::project(Arc::new(
                messenger_transport::HttpManifestFetcher::new()?,
            ))),
            net,
            link: link::LinkWatch::default(),
            meta,
            presence,
            avatars,
            photo_slots: Arc::new(tokio::sync::Semaphore::new(media::PHOTO_SLOTS)),
            preparing: media::Preparing::default(),
            videos: video::Videos::default(),
            calls,
            group_calls,
            reports: report::Reports::default(),
            bugs: bug::Bugs::default(),
            dm_history_state: dm_history::DmHistoryState::default(),
            search_backfill: Arc::default(),
            archive,
            pq,
            notify_waits: std::sync::atomic::AtomicBool::new(false),
        };
        // Before the session starts: it takes up the uploads left queued.
        rt.videos.set(transcoder);
        // Before any session: what came while the app was off is judged by
        // the bans of the manifest in use, one an update of the app brought
        // included (`banned`).
        if let Err(e) = rt.banned_follow_manifest().await {
            eprintln!("messenger: the banned keys of the manifest not applied: {e}");
        }
        if let Err(e) = rt.seed_media_servers().await {
            eprintln!("messenger: media servers from the manifest not applied: {e}");
        }
        if let Err(e) = rt.seed_call_nodes().await {
            eprintln!("messenger: call nodes from the manifest not applied: {e}");
        }
        // The index of the search: what came before it is put in, in the
        // background, batch by batch; a kill leaves it where it was.
        tokio::spawn({
            let (store, lock) = (rt.store.clone(), rt.search_backfill.clone());
            async move {
                let _one = lock.lock().await;
                let t = std::time::Instant::now();
                match search::backfill(&store, |_| {}).await {
                    Ok(done) if done.rows > 0 => {
                        eprintln!("messenger: the index of the search: {} rows put in, {} ms", done.rows, t.elapsed().as_millis())
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("messenger: the index of the search not written: {e}"),
                }
            }
        });
        // In the background: the start waits for nothing it does not need.
        tokio::spawn({
            let (store, outgoing) = (rt.store.clone(), rt.config.data_dir().join("outgoing"));
            async move {
                if let Err(e) = media::sweep_outgoing(&store, &outgoing, std::time::SystemTime::now()).await {
                    eprintln!("messenger: outgoing/ not swept: {e}");
                }
            }
        });
        tokio::spawn({
            let display = rt.config.data_dir().join("display");
            async move {
                media::sweep_display(&display, std::time::SystemTime::now()).await;
            }
        });
        if let (Some(keys), true) = (signer, rt.servers_chosen().await?) {
            rt.start_session(keys).await?;
        }
        Ok(rt)
    }

    pub fn config(&self) -> &MessengerConfig {
        &self.config
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn secrets(&self) -> &Arc<dyn SecretStore> {
        &self.secrets
    }

    pub fn identity(&self) -> &IdentityService {
        &self.identity
    }

    pub fn relays(&self) -> &RelayService {
        &self.relays
    }

    pub fn outbox(&self) -> &Outbox {
        &self.outbox
    }

    pub fn profiles(&self) -> &ProfileService {
        &self.profiles
    }

    pub fn contacts(&self) -> &ContactService {
        &self.contacts
    }

    pub fn nip05(&self) -> &Nip05Service {
        &self.nip05
    }

    /// Subscribe to UI events (`inbound.dm`, `inbound.meta`, `ignored`,
    /// `error`, `notify`). Lagging receivers drop old events.
    pub fn ui_events(&self) -> broadcast::Receiver<UiEvent> {
        self.ui.subscribe()
    }

    /// Public key of the running session, if any.
    pub async fn session_pubkey(&self) -> Option<PubKey> {
        self.session
            .lock()
            .await
            .as_ref()
            .and_then(|s| PubKey::parse(&s.keys.public_key().to_hex()))
    }

    async fn start_session(&self, keys: Keys) -> Result<()> {
        // A start is shown as connected, and what waited while the app was
        // off gets a try before its deadline is looked at.
        self.link.reset();
        self.outbox.hold_expiry(SystemClock.now().secs() + link::HOLD_EXPIRY_SECS);
        let pool = self.relays.pool().await;
        let keys_for_dm = keys.clone();
        self.presence.session_started().await;
        // Before the session: the list of my relations may come live from
        // the first moment, and only the keys read it.
        self.dm.set_signer(Some(keys_for_dm.clone()));
        // What the relays told the session of before is not this one's.
        self.pq.session_started();
        // The key hybrid wraps open with is in its slot before the ingress
        // reads the first event (`PqKeys::mine` sets it); a secret store
        // that does not answer leaves the slot as it was, and the loop of
        // the session reads again.
        if let Err(e) = self.pq.mine().await {
            eprintln!("messenger pq: the secret was not read at the start of the session: {e}");
        }
        let session = Session::start(
            self.store.clone(),
            self.relays.clone(),
            pool,
            keys,
            self.outbox.clone(),
            self.ui.clone(),
            self.dispatcher.clone(),
            self.dm.clone(),
            self.group_driver.groups.clone(),
            self.group_driver.clone(),
            self.presence.clone(),
            self.avatars.clone(),
            self.meta.clone(),
            self.archive.clone(),
            self.pq.clone(),
        )
        .await?;
        self.group_driver.groups.set_signer(Some(keys_for_dm.clone()));
        self.calls.service.set_signer(Some(keys_for_dm.clone()));
        self.group_calls.service.set_signer(Some(keys_for_dm));
        *self.session.lock().await = Some(session);
        // What the notifications showed while the app was away.
        self.take_pushed().await;
        // Who was approved on another device before the book followed it.
        match self.dm.fill_book_once().await {
            Ok(added) if !added.is_empty() => {
                let _ = self.ui.send(messenger_dm::contacts_updated(None));
            }
            Ok(_) => {}
            Err(e) => eprintln!("messenger contacts: the book was not filled from the chats: {e}"),
        }
        self.resubscribe_meta().await?;
        self.group_driver.session_started().await;
        // The inbox list of the home set waits on a device that is about
        // to turn the protection on by itself: the lists of the account
        // are read first (`PqKeys::hold_list`), and the loop lets it go.
        if let Some(me) = self.session_pubkey().await {
            self.pq.hold_list(&me).await;
        }
        if let Err(e) = self.publish_dm_relays(false).await {
            eprintln!("messenger: inbox relay list not published: {e}");
        }
        self.profile_to_private_servers().await;
        // The keys are here: what the closing of the app interrupted goes on.
        if self.config.resume_transfers {
            match self.resume_interrupted().await {
                Ok(0) => {}
                Ok(n) => eprintln!("messenger media: {n} interrupted transfers go on"),
                Err(e) => eprintln!("messenger media: interrupted transfers not taken up: {e}"),
            }
        }
        Ok(())
    }

    /// Takes the events the push handler showed and left
    /// (`messenger_ingress::push_inbox`) into the ingress of the running
    /// session, as history; how many. As a session starts and on every
    /// beat: the chat a notification opens holds its message before a
    /// relay answers, and the copy the relay brings later is a duplicate.
    pub async fn take_pushed(&self) -> usize {
        if self.session.lock().await.is_none() {
            return 0;
        }
        let events = messenger_ingress::push_inbox::take(&self.config.push_inbox_dir());
        if events.is_empty() {
            return 0;
        }
        let pool = self.relays.pool().await;
        let mut taken = 0;
        for raw in events {
            match pool.inject(raw).await {
                Ok(()) => taken += 1,
                Err(e) => eprintln!("messenger: an event of a push is not taken: {e}"),
            }
        }
        taken
    }

    // ─── The archive of the conversation (`crate::archive`) ───────────────

    /// Installs the archive of the conversation (`messenger-archive`, plan
    /// `internal/messenger-archive-plan.md`): from now on every event the
    /// ingress keeps is recorded in it, and the relay catch-up of a fresh
    /// database starts where the archive ends. `None` takes it away (the
    /// sync storage is gone). Takes effect at once, for the running
    /// session and the next ones; the handler of the sync entities
    /// (`messenger-app`) calls it when the storage opens.
    pub fn set_archive(&self, archive: Option<Arc<dyn archive::ArchiveHooks>>) {
        self.archive.install(archive);
    }

    /// Who the runtime tells that something a parked segment of the
    /// restore may have waited for came: a group's welcome landed, a
    /// private server was put in or taken out (`archive::ArchiveBridge::wake`).
    pub fn set_archive_waker(&self, waker: Option<archive::Waker>) {
        self.archive.set_waker(waker);
    }

    /// Replays what the archive restores into the running session, as
    /// history (`messenger_archive::Replayer`). Fails with `NotLoggedIn`
    /// between sessions.
    pub fn replayer(&self) -> Arc<dyn messenger_archive::Replayer> {
        self.archive.clone()
    }

    /// The archive has restored what a fresh device waits for before its
    /// relay catch-up (every segment, or as much as step B of the restore
    /// takes): the catch-up may go. Without this it goes after
    /// `archive::RESTORE_WAIT` anyway.
    pub fn archive_restored(&self) {
        self.archive.restored();
    }

    /// Feeds the archive the past this device holds from before the
    /// archive existed, once per identity, in the background; the handle
    /// answers how many events were handed over. Called by the handler
    /// when the archive becomes available; `NotLoggedIn` without a session
    /// (the wraps are opened with its keys), `Other` without an archive.
    pub fn archive_backfill(&self) -> Result<tokio::task::JoinHandle<Result<u64>>> {
        if !self.archive.is_installed() {
            return Err(MessengerError::Other("no archive installed".into()));
        }
        let keys = self.dm.session_keys().ok_or(MessengerError::NotLoggedIn)?;
        let bridge = self.archive.clone();
        Ok(tokio::spawn(async move { bridge.backfill(keys).await }))
    }

    /// A secret of the lock box came from the archive (`messenger_secret`,
    /// plan §4.3; `name` as the box spells it, `group.<id>.key.<kid>` or
    /// `group.<id>.link.<epoch>`): a key of a group opens what waited for
    /// it in `msg_group_pending`, as history. A link secret needs nothing
    /// done: it is read when a join is proven. Nothing without a session.
    pub async fn group_secret_arrived(&self, name: &str) -> Result<()> {
        let Some(rest) = name.strip_prefix("group.") else { return Ok(()) };
        let Some((group_id, key_id)) = rest.split_once(".key.") else { return Ok(()) };
        if group_id.is_empty() || key_id.is_empty() {
            return Ok(());
        }
        self.group_driver.key_arrived(group_id, key_id).await
    }

    /// Tell the world where we read DMs (kind 10050): our enabled write
    /// relays. Published only when the set changed, unless `force`.
    ///
    /// Per server (internal/messenger-wire.md, «Серверы»): the home set's
    /// list names its relays and goes to them; a private server's names its
    /// own relays and goes to that server alone, so it never learns of the
    /// others and they never learn of it.
    pub async fn publish_dm_relays(&self, force: bool) -> Result<()> {
        let keys = self.session_keys().await?;
        if !self.pq.list_held() {
            self.publish_dm_relays_of(&keys, None, force).await?;
        }
        for server in scopes::private_servers(&self.store).await {
            if let Err(e) = self.publish_dm_relays_of(&keys, Some(&server), force).await {
                eprintln!("messenger: the inbox relay list of a private server not published: {e}");
            }
        }
        Ok(())
    }

    async fn publish_dm_relays_of(&self, keys: &Keys, server: Option<&str>, force: bool) -> Result<()> {
        publish_inbox_list(&self.store, &self.relays, &self.outbox, keys, server, force).await
    }

    /// Profiles and inbox relays of whom we care about (`MetaFollow::peers`)
    /// and my follow list, sent now. What comes from the relays is followed
    /// up by the session's own loop (`meta::MetaFollow::follow_loop`).
    async fn resubscribe_meta(&self) -> Result<()> {
        let Some(me) = self.session_pubkey().await else { return Ok(()) };
        self.meta.resubscribe(&me, true).await?;
        Ok(())
    }

    // ─── Chats / DM ─────────────────────────────────────────────────────────

    pub fn dm(&self) -> &DmService {
        &self.dm
    }

    /// Open (creating if needed) the chat with `peer` (hex or npub) and
    /// start following the peer's profile and inbox relays. The profile is
    /// asked again at every opening, as the UI does for a chat opened from
    /// the list (`profiles.request`).
    /// `peer@<server id>` opens the private chat on that server.
    pub async fn chat_open(&self, peer: &str) -> Result<ChatView> {
        let chat = self.peer_addr(peer).await?;
        let pk = chat.key.clone();
        let existed = self.dm.chat(&chat.chat_id()).await?.is_some();
        let view = self.dm.open_chat(&chat).await?;
        if self.session.lock().await.is_some() {
            let _ = self.request_profile_on(&pk, chat.server()).await;
            // The post-quantum key of the peer is asked for behind the
            // opening when none is held, so that the first message of the
            // chat finds the answer and does not wait for it.
            if let Some(me) = self.session_pubkey().await {
                if pk != me && self.pq.key_of(&pk, &me).await.ok().flatten().is_none() {
                    self.pq.ensure_behind(&pk, chat.server(), &me);
                }
            }
            if !existed {
                let _ = self.resubscribe_meta().await;
            }
        }
        Ok(view)
    }

    async fn publish_prepared(&self, p: Prepared) -> Result<MessageView> {
        let peer = messenger_dm::DmPeer::of_chat(&p.message.chat_id).map(|c| c.key);
        // A new message is tried for an hour, both copies; an edit or a
        // deletion until it leaves.
        // By an invitation the accept leads: it opens the door the text
        // walks through. A plain request is the other way round: the text
        // first, the accept after it.
        if p.followups_first {
            for out in &p.followups {
                self.outbox.enqueue(out.clone()).await?;
            }
        }
        let local_id = self.enqueue_copy(p.to_peer, p.expiring).await?;
        self.dm.attach_outbox(&p.tracking_id, &local_id).await?;
        if let Some(own) = p.to_self {
            let own_id = self.enqueue_copy(own, p.expiring).await?;
            self.dm.attach_outbox_self(&p.tracking_id, &own_id).await?;
        }
        // A request: the accept goes out after the text, and the peer
        // joins the address book.
        if !p.followups_first {
            // With the text's deadline: the request's text and its accept
            // give up together, so the peer never gets a bare accept. The
            // invitation's accept above keeps none on purpose.
            for out in p.followups {
                self.enqueue_copy(out, p.expiring).await?;
            }
        }
        if p.became_contact {
            if let (Some(me), Some(peer)) = (self.session_pubkey().await, &peer) {
                if self.contacts.add(&me, peer.as_hex(), None).await.is_ok() {
                    let _ = self.ui.send(messenger_dm::contacts_updated(Some(peer)));
                }
                let _ = self.resubscribe_meta().await;
            }
        }
        for ev in p.events {
            let _ = self.ui.send(ev);
        }
        // Published in the background: the caller gets the stored message at
        // once and the status follows as an event.
        self.outbox.kick();
        for ev in self.dm.sync_statuses().await? {
            let _ = self.ui.send(ev);
        }
        Ok(self.dm.message(&p.message.id).await?.unwrap_or(p.message))
    }

    /// Send a plain text to `to`: a person (hex or npub) or a group (`group:<id>`).
    pub async fn dm_send_text(&self, to: &str, text: &str, reply_to: Option<&str>) -> Result<MessageView> {
        self.dm_send_text_as(to, text, TextFormat::Plain, reply_to).await
    }

    /// Send a text written as `format` (plain or Markdown).
    pub async fn dm_send_text_as(&self, to: &str, text: &str, format: TextFormat, reply_to: Option<&str>) -> Result<MessageView> {
        self.dm_send_text_with(to, text, format, reply_to, None).await
    }

    /// A text with the buttons of a bot under it (`kb`, platform-spec
    /// §9.7), to a person or a group. A keyboard over a limit is refused
    /// with its code (`kb_rows`, `kb_label_long`, …) and nothing leaves.
    pub async fn dm_send_text_with(
        &self,
        to: &str,
        text: &str,
        format: TextFormat,
        reply_to: Option<&str>,
        kb: Option<&messenger_core::Keyboard>,
    ) -> Result<MessageView> {
        let keys = self.session_keys().await?;
        if let Some(group) = to.strip_prefix("group:") {
            return self.group_send_text_with(group, text, format, reply_to, kb).await;
        }
        let chat = self.peer_addr(to).await?;
        let first = self.dm.chat(&chat.chat_id()).await?.is_none();
        let prepared = self.dm.prepare_text_with(&keys, &chat, text, format, reply_to, kb).await?;
        if first {
            let _ = self.request_profile_on(&chat.key, chat.server()).await;
            let _ = self.resubscribe_meta().await;
        }
        self.publish_prepared(prepared).await
    }

    pub async fn dm_edit(&self, message_id: &str, text: &str) -> Result<MessageView> {
        self.dm_edit_as(message_id, text, TextFormat::Plain).await
    }

    /// Replace the text of my message and how it is written.
    pub async fn dm_edit_as(&self, message_id: &str, text: &str, format: TextFormat) -> Result<MessageView> {
        self.dm_edit_with(message_id, text, format, None).await
    }

    /// Replace the text of my message and its buttons: `kb` replaces the
    /// keyboard, none takes it away (and with it the press of whoever
    /// pressed, on their device).
    pub async fn dm_edit_with(&self, message_id: &str, text: &str, format: TextFormat, kb: Option<&messenger_core::Keyboard>) -> Result<MessageView> {
        let keys = self.session_keys().await?;
        if self.is_group_message(message_id).await? {
            return self.group_edit_with(message_id, text, format, kb).await;
        }
        let prepared = self.dm.prepare_edit_with(&keys, message_id, text, format, kb).await?;
        self.publish_prepared(prepared).await
    }

    /// `for_everyone` retracts our own message at the peer too; otherwise
    /// the message is hidden on my devices only.
    pub async fn dm_delete(&self, message_id: &str, for_everyone: bool) -> Result<()> {
        if for_everyone && self.is_group_message(message_id).await? {
            return self.group_delete(message_id).await;
        }
        if for_everyone {
            let keys = self.session_keys().await?;
            let prepared = self.dm.prepare_delete(&keys, message_id).await?;
            self.publish_prepared(prepared).await?;
        } else {
            // Without a session the note to my other devices cannot leave,
            // and the message would stay on them for good: refused rather
            // than hidden here alone.
            self.session_keys().await?;
            let note = self.dm.delete_local(message_id).await?;
            self.tell_own_devices(&note).await;
        }
        // Its file goes no further, in either direction.
        self.cancel_transfers_of_message(message_id).await;
        Ok(())
    }

    /// The chat was read on this device; my other devices are told.
    pub async fn chat_mark_read(&self, chat_id: &str) -> Result<()> {
        if let Some(note) = self.dm.mark_read(chat_id).await? {
            self.tell_own_devices(&note).await;
            // The peer hears of it now, not at the next tick of the session.
            if let Err(e) = self.flush_receipts().await {
                eprintln!("messenger receipts: {e}");
            }
        }
        Ok(())
    }

    /// A note for my other devices (`messenger_dm::own`). What is done here
    /// stays done when the note cannot leave: locked, or a broken outbox.
    /// A note about a private chat or a group of a private server (read, a
    /// message removed for me) goes to its server alone, where my devices
    /// that have it hear it.
    async fn tell_own_devices(&self, note: &messenger_core::Envelope) {
        let Ok(keys) = self.session_keys().await else { return };
        let chat = note.str_field("chat").unwrap_or("");
        // A group of a private server too: the note goes where the group
        // lives, and nowhere when that is not read (a group of a server
        // removed on purpose is closed, never the home set's).
        let server = match chat.strip_prefix("group:") {
            Some(group) => match scopes::server_of_group(&self.store, group).await {
                Ok(server) => server,
                Err(_) => return,
            },
            None => messenger_dm::DmPeer::of_chat(chat).and_then(|c| c.server),
        };
        let sent = async {
            let event = self.dm.wrap_own_on(&keys, &note.encode(), SystemClock.now().secs(), server.as_deref()).await?;
            self.enqueue_and_pump(messenger_dm::to_my_devices(server.as_deref(), event)).await
        };
        if let Err(e) = sent.await {
            let _ = self.ui.send(UiEvent {
                name: "error".into(),
                payload: serde_json::json!({ "family": "own", "error": e.to_string() }),
            });
        }
    }

    /// The relation with `peer`: `<key>` the home chat's, `<key>@<server>`
    /// a private chat's (`addr`).
    pub async fn dm_relation(&self, peer: &str) -> Result<RelationView> {
        let chat = self.peer_addr(peer).await?;
        self.dm.relation(&chat).await
    }

    /// Relationship action: request, accept, decline, block, unblock,
    /// remove. Publishes the signals and keeps the address book in step.
    /// In a private chat (`<key>@<server>`) it is that chat's relation,
    /// and the signals go to its server.
    pub async fn dm_act(&self, peer: &str, action: Action) -> Result<RelationView> {
        let keys = self.session_keys().await?;
        let chat = self.peer_addr(peer).await?;
        let result = self.dm.act(&keys, &chat, action).await?;
        self.after_act(&keys, &chat, action, result).await
    }

    /// A request to `peer` by an invitation of theirs (`invite`, the
    /// secret of a link, a code or a QR): with a `text`, the text goes as
    /// the one message of a request and the accept with the secret after
    /// it, so their device lets me in and the text lands in an open chat;
    /// without one, the accept alone (a link pasted, a QR scanned). Without
    /// an invitation it is the request of today: the text, or the quiet
    /// add of a contact.
    pub async fn dm_request(&self, peer: &str, invite: Option<&str>, text: Option<&str>) -> Result<RelationView> {
        let keys = self.session_keys().await?;
        let chat = self.peer_addr(peer).await?;
        match (invite, text) {
            (None, None) => self.dm_act(peer, Action::Request).await,
            (None, Some(text)) => {
                self.dm_send_text(peer, text, None).await?;
                self.dm.relation(&chat).await
            }
            (Some(invite), None) => {
                let result = self.dm.request_by_invite(&keys, &chat, invite).await?;
                self.after_act(&keys, &chat, Action::Request, result).await
            }
            (Some(invite), Some(text)) => {
                let first = self.dm.chat(&chat.chat_id()).await?.is_none();
                let prepared = self.dm.prepare_request_text(&keys, &chat, text, invite).await?;
                if first {
                    let _ = self.request_profile_on(&chat.key, chat.server()).await;
                    let _ = self.resubscribe_meta().await;
                }
                self.publish_prepared(prepared).await?;
                self.dm.relation(&chat).await
            }
        }
    }

    /// What follows an action of mine on the relationship: the signals go
    /// out, the address book, the profile and presence follow, the page is
    /// told. The book and presence are of the home set: an action in a
    /// private chat leaves them as they are.
    async fn after_act(&self, keys: &Keys, chat: &messenger_dm::DmPeer, action: Action, result: messenger_dm::ActionResult) -> Result<RelationView> {
        let pk = chat.key.clone();
        for out in result.outbounds {
            self.outbox.enqueue(out).await?;
        }
        if chat.is_private() {
            if matches!(action, Action::Accept | Action::Request) {
                let _ = self.request_profile_on(&pk, chat.server()).await;
                let _ = self.resubscribe_meta().await;
            }
            for ev in result.events {
                let _ = self.ui.send(ev);
            }
            let _ = self.ui.send(UiEvent { name: "chats.updated".into(), payload: serde_json::json!({}) });
            self.outbox.kick();
            return Ok(result.relation);
        }
        let me = PubKey::parse(&keys.public_key().to_hex()).expect("valid pubkey");
        let is_contact = self.contacts.is_contact(&pk).await?;
        match action {
            Action::Accept | Action::Request => {
                if !is_contact {
                    if self.contacts.add(&me, pk.as_hex(), None).await.is_ok() {
                        let _ = self.ui.send(messenger_dm::contacts_updated(Some(&pk)));
                    }
                    let _ = self.request_profile(&pk).await;
                    let _ = self.resubscribe_meta().await;
                }
            }
            Action::Remove if is_contact => {
                self.contacts.remove(&pk).await?;
                let _ = self.ui.send(messenger_dm::contacts_updated(Some(&pk)));
            }
            _ => {}
        }
        // Whoever was told my presence key may no longer watch it, and the
        // page no longer shows the peer (`presence_list` leaves it out).
        if matches!(action, Action::Remove | Action::Block) {
            if let Err(e) = self.presence_rotate().await {
                eprintln!("messenger presence: key not moved: {e}");
            }
            let _ = self.ui.send(UiEvent {
                name: presence::UI_EVENT_PRESENCE_KEYS_CHANGED.into(),
                payload: serde_json::json!({ "peer": pk.as_hex() }),
            });
        }
        for ev in result.events {
            let _ = self.ui.send(ev);
        }
        let _ = self.ui.send(UiEvent { name: "chats.updated".into(), payload: serde_json::json!({}) });
        self.outbox.kick();
        Ok(result.relation)
    }

    pub async fn dm_blocked(&self) -> Result<Vec<String>> {
        self.dm.blocked_peers().await
    }

    /// The link of an invitation of mine as a QR code (SVG): a link or a
    /// QR invitation has one, a code has none (`invite_no_link`).
    pub async fn invite_qr(&self, id: &str) -> Result<String> {
        let link = self.invite_link(id).await?.ok_or_else(|| MessengerError::Invalid("invite_no_link".into()))?;
        messenger_groups::qr::link_svg(&link)
    }

    /// Put a failed message back in front of the queue. What its copies
    /// carry is looked at as they leave: one sealed under NIP-44 to
    /// somebody whose key came since goes sealed anew, hybrid
    /// (`DmService::reseal_queued`).
    pub async fn dm_retry(&self, message_id: &str) -> Result<()> {
        let local_id = self.dm.outbox_id_for_retry(message_id).await?;
        self.outbox.retry_now(&local_id).await?;
        // My own copy, when it was given up with the peer's: my other
        // devices get the message too.
        if let Some(own) = self.dm.outbox_self_of(message_id).await? {
            let given_up = messenger_store::outbox::get(&self.store, &own).await?.is_some_and(|r| r.state == messenger_store::outbox::STATE_ABANDONED);
            if given_up {
                self.outbox.retry_now(&own).await?;
            }
        }
        self.outbox.kick();
        for ev in self.dm.sync_statuses().await? {
            let _ = self.ui.send(ev);
        }
        Ok(())
    }

    // ─── Profiles / contacts ────────────────────────────────────────────────

    /// Ask relays for one profile (answer arrives through ingress as
    /// `profile.updated`). Cheap, idempotent per pubkey.
    pub async fn request_profile(&self, pubkey: &PubKey) -> Result<()> {
        self.request_profile_on(pubkey, None).await
    }

    /// The same on `server`: the peer of a private chat publishes its
    /// profile there (and may have none at home), and nothing of the
    /// private chat is asked of the home set.
    pub(crate) async fn request_profile_on(&self, pubkey: &PubKey, server: Option<&str>) -> Result<()> {
        let pool = self.relays.pool().await;
        pool.send(Outbound::Subscribe {
            id: SubId(scopes::sub_id(&format!("profile-{}", pubkey.short()), server)),
            filter: filters::profile_of(pubkey),
            scope: scopes::of_server(server),
        })
        .await?;
        Ok(())
    }

    pub async fn my_profile(&self) -> Result<Option<ProfileView>> {
        match self.session_pubkey().await {
            Some(me) => self.profiles.get(&me).await,
            None => Ok(None),
        }
    }

    /// Sign and publish our kind 0; the cache is updated immediately.
    /// `picture` stays what the last kind 0 said: only the avatar's own
    /// commands and its keeper (`crate::avatars`) change it, so a profile
    /// saved on a device that has not yet taken on an avatar set elsewhere
    /// does not take it away.
    pub async fn publish_own_profile(&self, input: &ProfileInput) -> Result<ProfileView> {
        let keys = self.session_keys().await?;
        let event = self.profiles.build_own(&keys, input, messenger_contacts::Picture::Keep).await?;
        self.enqueue_and_pump(Outbound::PublishOwn { event }).await?;
        self.profile_to_private_servers().await;
        let me = PubKey::parse(&keys.public_key().to_hex()).expect("valid pubkey");
        self.profiles.get(&me).await?.ok_or_else(|| MessengerError::Storage("own profile missing after publish".into()))
    }

    /// Sign and publish our kind 3 from `msg_follows`.
    pub async fn publish_follow_list(&self) -> Result<()> {
        let keys = self.session_keys().await?;
        let event = self.contacts.build_follow_list(&keys).await?;
        self.enqueue_and_pump(Outbound::PublishOwn { event }).await
    }

    /// Add a contact (hex/npub or NIP-05), fetch its profile, resubscribe.
    pub async fn contact_add(&self, key_or_nip05: &str, nickname: Option<&str>) -> Result<ContactView> {
        let me = self.session_pubkey().await.ok_or(MessengerError::NotLoggedIn)?;
        let input = key_or_nip05.trim();
        let key = if input.contains('@') || (!input.starts_with("npub1") && input.len() != 64 && input.contains('.')) {
            self.nip05_allowed().await?;
            self.nip05.resolve(input).await?.as_hex().to_string()
        } else {
            input.to_string()
        };
        let view = self.contacts.add(&me, &key, nickname).await?;
        if let Some(pk) = PubKey::parse(&view.pubkey) {
            // Silent unless there is a past to mend (see the matrix).
            let _ = self.dm_act(pk.as_hex(), Action::Request).await;
        }
        if let Some(pk) = PubKey::parse(&view.pubkey) {
            let _ = self.request_profile(&pk).await;
        }
        let _ = self.resubscribe_meta().await;
        Ok(view)
    }

    pub async fn contact_update(&self, pubkey: &PubKey, patch: &ContactPatch) -> Result<ContactView> {
        self.contacts.update(pubkey, patch).await
    }

    pub async fn contact_remove(&self, pubkey: &PubKey) -> Result<()> {
        // The signal is derived from the state before the removal. Without
        // it (no session) the presence key still moves on.
        if self.dm_act(pubkey.as_hex(), Action::Remove).await.is_err() {
            if let Err(e) = self.presence_rotate().await {
                eprintln!("messenger presence: key not moved: {e}");
            }
        }
        self.contacts.remove(pubkey).await
    }

    /// Follow/unfollow and republish kind 3.
    pub async fn contact_set_followed(&self, pubkey: &PubKey, followed: bool) -> Result<()> {
        self.contacts.set_followed(pubkey, followed).await?;
        self.publish_follow_list().await
    }

    /// Check the profile's NIP-05 claim and record the result.
    pub async fn verify_nip05(&self, pubkey: &PubKey) -> Result<bool> {
        let Some(profile) = self.profiles.get(pubkey).await? else {
            return Err(MessengerError::Invalid("profile unknown".into()));
        };
        let Some(nip05) = profile.nip05 else {
            return Err(MessengerError::Invalid("profile has no NIP-05".into()));
        };
        self.nip05_allowed().await?;
        let ok = self.nip05.verify(&nip05, pubkey).await?;
        let now = messenger_core::traits::SystemClock.now().secs();
        self.profiles.set_nip05_verified(pubkey, if ok { Some(now) } else { None }).await?;
        Ok(ok)
    }

    /// A NIP-05 name is asked of its domain, outside: never in silent mode.
    async fn nip05_allowed(&self) -> Result<()> {
        if self.relays.is_silent().await? {
            return Err(MessengerError::Transport("silent mode".into()));
        }
        Ok(())
    }

    async fn session_keys(&self) -> Result<Keys> {
        self.session.lock().await.as_ref().map(|s| s.keys.clone()).ok_or(MessengerError::NotLoggedIn)
    }

    async fn enqueue_copy(&self, out: Outbound, expiring: bool) -> Result<String> {
        if expiring {
            self.outbox.enqueue_message(out).await
        } else {
            self.outbox.enqueue(out).await
        }
    }

    async fn enqueue_and_pump(&self, out: Outbound) -> Result<()> {
        self.outbox.enqueue(out).await?;
        self.outbox.kick();
        Ok(())
    }

    async fn stop_session(&self) {
        // The emoji counted since the last map: queued now, sent by the next
        // session if not by this one.
        let keys = self.session.lock().await.as_ref().map(|s| s.keys.clone());
        if let Some(keys) = &keys {
            if let Err(e) = reactions::send_emoji_snapshot(&self.dm, &self.outbox, keys, SystemClock.now().secs(), true).await {
                eprintln!("messenger emoji: {e}");
            }
            self.send_ui_prefs_closing(keys).await;
        }
        // The pump of the session goes before the call is ended: the end
        // is sent below by one pump of our own, not by one stopped halfway.
        let session = self.session.lock().await.take();
        if let Some(s) = &session {
            s.stop();
        }
        self.presence.session_stopped();
        // A call under way ends as a hang-up while the keys are still here:
        // the peer hears of it now, not after a timeout of its connection.
        // The room of a group call is left the same way.
        let goodbye = keys.is_some() && (self.end_call_before_leaving().await | self.leave_group_call_before_leaving().await);
        self.dm.set_signer(None);
        self.group_driver.groups.set_signer(None);
        self.calls.service.set_signer(None);
        self.group_calls.service.set_signer(None);
        if goodbye {
            let routed = scopes::Routed { store: self.store.clone(), pool: self.relays.pool().await };
            if tokio::time::timeout(calls::GOODBYE_WAIT, self.outbox.pump(&routed)).await.is_err() {
                eprintln!("messenger calls: the end of the call waits for the next session");
            }
        }
    }

    /// Re-check which key should sign and (re)start the session when that
    /// changed. Call after identity create/import/delete and after the host
    /// unlocks secrets. Idempotent and cheap when nothing changed.
    pub async fn refresh_signer(&self) -> Result<bool> {
        // The key made or imported is another identity's than the data
        // was: the store is wiped (`IdentityService::persist`); its files
        // and what the services hold of it go before a session starts.
        if self.identity.take_wiped() {
            self.account_wiped().await;
        }
        // No session until the user has chosen whose servers to use: it
        // would publish our inbox relays.
        let signer = match self.servers_chosen().await? {
            true => load_signer(&self.identity).await,
            false => None,
        };
        let wanted = signer.as_ref().map(|k| k.public_key().to_hex());
        let current = self.session.lock().await.as_ref().map(|s| s.keys.public_key().to_hex());
        if wanted == current {
            return Ok(false);
        }
        self.stop_session().await;
        // The connections kept for the downloads of the one before carry
        // no request of the next (`MediaService::forget_connections`).
        self.media.forget_connections();
        // The pool binds its authenticator at construction: rebuild it.
        self.relays.set_signer(signer.clone()).await?;
        if let Some(keys) = signer {
            self.start_session(keys).await?;
        }
        Ok(true)
    }

    /// What the wipe of the store left of the identity before
    /// (`messenger_store::account::wipe`): the files of its media and its
    /// avatars, what the notifications brought for it, the keys of its
    /// groups in the secret store and their logs in memory. The pages are
    /// told to read their lists again.
    async fn account_wiped(&self) {
        let dirs = (self.media.cache_dir().to_path_buf(), self.config.avatars_dir(), self.config.push_inbox_dir());
        let removed = tokio::task::spawn_blocking(move || {
            let (media, avatars, inbox) = dirs;
            // The media cache keeps a folder per file, named by its hash;
            // its lock and the runs of transfers stay.
            remove_entries(&media, |name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()));
            remove_entries(&avatars, |_| true);
            remove_entries(&inbox, |_| true);
        })
        .await;
        if let Err(e) = removed {
            eprintln!("messenger: the files of the identity before were not removed: {e}");
        }
        if let Err(e) = self.group_driver.groups.forget_gone().await {
            eprintln!("messenger groups: the keys of the identity before stay owed: {e}");
        }
        let _ = self.ui.send(UiEvent { name: messenger_dm::UI_EVENT_CHATS_UPDATED.into(), payload: serde_json::json!({}) });
        let _ = self.ui.send(messenger_dm::contacts_updated(None));
    }

    async fn servers_chosen(&self) -> Result<bool> {
        Ok(self.relays.servers_mode().await?.is_some())
    }

    /// Relay set changed (add/remove/toggle): the pool object is the same,
    /// nostr-sdk re-applies subscriptions to new relays, nothing to restart.
    /// Kept as an explicit hook for hosts.
    pub async fn relays_changed(&self) -> Result<()> {
        Ok(())
    }

    pub async fn status(&self) -> Result<RuntimeStatus> {
        let relays = self.relays.list().await?;
        let (session_active, ingress) = match self.session.lock().await.as_ref() {
            Some(s) => {
                let (received, duplicates, dispatched, dm, ignored) = s.stats();
                (true, IngressCounters { received, duplicates, dispatched, dm, ignored })
            }
            None => (false, IngressCounters::default()),
        };
        Ok(RuntimeStatus {
            version: messenger_core::VERSION.to_string(),
            data_dir: self.config.data_dir().to_string_lossy().into_owned(),
            schema_version: self.store.schema_version().await?,
            secrets_unlocked: self.secrets.is_unlocked().await,
            identity_present: self.identity.get().await?.is_some(),
            session_active,
            relays_total: relays.iter().filter(|r| r.enabled).count(),
            relays_connected: relays.iter().filter(|r| r.state == RelayState::Connected).count(),
            silent_mode: self.relays.is_silent().await?,
            link: self.link.state(),
            manifest_serial: self.relays.manifest_serial().await?,
            region: self.relays.region().await?,
            servers_mode: self.relays.servers_mode().await?,
            ingress,
            outbox_pending: self.outbox.pending().await?,
        })
    }

    /// Stop background work, close the door of the bridges and the
    /// database. Idempotent.
    pub async fn shutdown(&self) {
        // Transfers here pause, and the data folder is let go: a runtime
        // started again in this process recovers as after a restart.
        self.media.release();
        self.videos.end();
        self.stop_session().await;
        self.group_signals.abort();
        self.calls_follow.abort();
        self.calls.stop();
        self.group_calls.stop();
        self.relays.shutdown().await;
        self.net.shutdown();
        self.store.close().await;
    }
}

/// Remove the files and folders in `dir` whose name `pick` takes; a folder
/// that is not there has nothing to remove.
fn remove_entries(dir: &std::path::Path, pick: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !pick(&name) {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        if let Err(e) = removed {
            eprintln!("messenger: {} was not removed: {e}", path.display());
        }
    }
}

/// Keys for the pool signer, or `None` when there is no identity or the
/// secrets are locked. Locked is not an error here: the pool works without
/// a signer until the host unlocks and `refresh_signer` runs.
async fn load_signer(identity: &IdentityService) -> Option<Keys> {
    match identity.load_keys().await {
        Ok(k) => Some(k),
        Err(MessengerError::NotLoggedIn) | Err(MessengerError::SecretsLocked) => None,
        Err(e) => {
            eprintln!("messenger: signer unavailable: {e}");
            None
        }
    }
}

/// What the tests of the runtime share.
#[cfg(test)]
pub(crate) mod testing {
    /// A fresh key taken in as an nsec: what a test needs of an identity.
    /// `create` makes the backup string it shows once as well, an scrypt of
    /// N = 2^16 that takes seconds in a debug build, and every runtime a
    /// test started paid it; the tests of `create` and of the backup keep
    /// it.
    ///
    /// The device is one of an account without the layer in a world
    /// without it: its home relays said that its account has no key
    /// record (`PqKeys::mark_told`), and a question that cannot be put to
    /// any relay is taken as answered «nobody has one» (`PqKeys::tell_offline`),
    /// so it writes under NIP-44 as a client without the layer does,
    /// which is what the tests that are not about the protection mean.
    /// This is not the device of the app: there every account has the
    /// protection, a device that knows nothing of its account is refused
    /// its messages (`pq_own_key_unknown`), and one that has no word
    /// about its peer too (`pq_peer_key_unknown`). The tests of that
    /// start from [`log_in_protected`] or make their own devices.
    pub(crate) async fn log_in(rt: &crate::MessengerRuntime) -> crate::Identity {
        let nsec = messenger_identity::keys::nsec(&nostr::key::Keys::generate());
        let identity = rt.identity().import_nsec(&nsec).await.unwrap();
        rt.pq.tell_offline();
        rt.pq.mark_told(&identity.pubkey).await;
        identity
    }

    /// The device of the app as every account has it from 5.3.0: a fresh
    /// key taken in as an nsec, the post-quantum secret of the account
    /// made on this device, the home relays `urls`, the session running,
    /// and the key record of the account out on them. Nothing stands in
    /// for the relays: every question about a key record goes to them
    /// and is judged by what they answer, so a test that starts here
    /// goes the way of the app — the secret of the identity, the loop of
    /// the session, `pqkeys::Directory`, the rule of the seal. The
    /// relays must answer about key records while this runs (the record
    /// is published after they were asked of it).
    pub(crate) async fn log_in_protected(rt: &crate::MessengerRuntime, urls: &[&str]) -> crate::Identity {
        for url in urls {
            rt.relays().add_user(url, None).await.unwrap();
        }
        rt.servers_use_own().await.unwrap();
        let nsec = messenger_identity::keys::nsec(&nostr::key::Keys::generate());
        let identity = rt.identity().import_nsec(&nsec).await.unwrap();
        rt.identity().pq_create().await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        // A bound on the setup, not an assertion of time.
        for _ in 0..600 {
            if rt.pq_state().await.unwrap() == crate::pqkeys::PqState::Ready {
                return identity;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("the key record of the account did not get out to {urls:?}");
    }

    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;

    /// A way to the relay `target` on an address of its own. Shut, it
    /// takes a connection and drops it at once (a relay out of reach),
    /// counting it; with a hold, a new connection waits that long before
    /// it is carried (a relay slow to reach). What it carries already is
    /// left alone, until it is cut ([`Door::cut`]).
    pub(crate) struct Door {
        pub(crate) url: String,
        open: Arc<AtomicBool>,
        hold_ms: Arc<AtomicU64>,
        refused: Arc<AtomicUsize>,
        carried: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Door {
        pub(crate) async fn to(target: &str) -> Door {
            let to = target.trim_start_matches("ws://").to_string();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let (open, hold_ms, refused) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicUsize::new(0)));
            let (is_open, hold, count) = (open.clone(), hold_ms.clone(), refused.clone());
            let carried: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
            let carrying = carried.clone();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut inbound, _)) = listener.accept().await else { return };
                    if !is_open.load(SeqCst) {
                        count.fetch_add(1, SeqCst);
                        drop(inbound);
                        continue;
                    }
                    let (to, wait) = (to.clone(), std::time::Duration::from_millis(hold.load(SeqCst)));
                    let one = tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        if let Ok(mut outbound) = tokio::net::TcpStream::connect(&to).await {
                            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        }
                    });
                    carrying.lock().unwrap().push(one);
                }
            });
            Door { url, open, hold_ms, refused, carried, task }
        }

        /// What it carries now is dropped: the device sees its link fall.
        pub(crate) fn cut(&self) {
            for one in self.carried.lock().unwrap().drain(..) {
                one.abort();
            }
        }

        pub(crate) fn set_open(&self, on: bool) {
            self.open.store(on, SeqCst);
        }

        /// New connections wait `hold` before they are carried.
        pub(crate) fn set_hold(&self, hold: std::time::Duration) {
            self.hold_ms.store(hold.as_millis() as u64, SeqCst);
        }

        pub(crate) fn refused(&self) -> usize {
            self.refused.load(SeqCst)
        }
    }

    impl Drop for Door {
        fn drop(&mut self) {
            self.task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_testkit::MemorySecretStore;

    #[tokio::test]
    async fn starts_reports_status_and_shuts_down() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg.clone(), secrets).await.unwrap();
        servers::use_veydan_offline(&rt).await;

        let st = rt.status().await.unwrap();
        assert_eq!(st.version, messenger_core::VERSION);
        assert!(st.schema_version >= 4);
        assert!(st.secrets_unlocked);
        assert!(!st.identity_present);
        assert!(!st.session_active);
        assert!(st.manifest_serial.is_some());
        assert!(st.relays_total >= 1);
        assert_eq!(st.outbox_pending, 0);
        assert!(cfg.db_path().exists());

        rt.shutdown().await;
    }

    /// A NIP-05 name is asked of its domain: not in silent mode.
    #[tokio::test]
    async fn nip05_is_not_asked_in_silent_mode() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        rt.relays().set_silent(true).await.unwrap();
        for id in ["alice@example.com", "example.com"] {
            let e = rt.contact_add(id, None).await.unwrap_err();
            assert!(e.to_string().contains("silent mode"), "{id}: {e}");
        }
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn media_servers_follow_the_manifest_and_keep_the_users_own() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg.clone(), secrets.clone()).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        // What an earlier manifest brought, and what the user added.
        let old = MediaServerInput {
            id: Some("veydan-node-1-s3".into()),
            kind: "s3".into(),
            url: "https://node-1.veydan.net:9000".into(),
            bucket: Some("veydan-media".into()),
            source: Some("manifest".into()),
            ..Default::default()
        };
        rt.media_server_put(old).await.unwrap();
        rt.media_server_put(MediaServerInput { kind: "blossom".into(), url: "https://mine.example".into(), ..Default::default() })
            .await
            .unwrap();
        rt.shutdown().await;

        let rt = MessengerRuntime::start(cfg, secrets).await.unwrap();
        let ids: Vec<String> = rt.media_servers().await.unwrap().into_iter().map(|s| s.id).collect();
        assert!(!ids.contains(&"veydan-node-1-s3".to_string()), "gone from the manifest, gone from the app");
        let manifest = messenger_transport::Manifest::parse_content(messenger_transport::EMBEDDED_MANIFEST_JSON).unwrap();
        let of_manifest = &manifest.media_for_region("default")[0].id;
        assert!(ids.contains(of_manifest), "{of_manifest} from the manifest: {ids:?}");
        assert!(ids.contains(&"blossom-mine-example".to_string()), "the user's own server stays: {ids:?}");
        rt.shutdown().await;
    }

    async fn start_net_mode(cfg: &MessengerConfig, secrets: &Arc<MemorySecretStore>) -> (MessengerRuntime, net::NetMode) {
        let rt = MessengerRuntime::start(cfg.clone(), secrets.clone()).await.unwrap();
        let mode = rt.net_status().await.unwrap().mode;
        (rt, mode)
    }

    #[tokio::test]
    async fn bridge_is_auto_in_a_new_install_and_stays_after_registration() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let (rt, mode) = start_net_mode(&cfg, &secrets).await;
        assert_eq!(mode, net::NetMode::Auto);
        assert_eq!(settings::get(&rt.store, net::KEY_MODE).await.unwrap().as_deref(), Some("auto"), "written at the first start");
        crate::testing::log_in(&rt).await;
        rt.shutdown().await;
        let (rt, mode) = start_net_mode(&cfg, &secrets).await;
        assert_eq!(mode, net::NetMode::Auto, "registration does not turn it off");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn bridge_is_off_in_an_install_from_before_and_a_choice_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg.clone(), secrets.clone()).await.unwrap();
        // An install from before: identity, and no `net.mode` key.
        crate::testing::log_in(&rt).await;
        settings::delete(&rt.store, net::KEY_MODE).await.unwrap();
        rt.shutdown().await;
        let (rt, mode) = start_net_mode(&cfg, &secrets).await;
        assert_eq!(mode, net::NetMode::Off);
        assert_eq!(settings::get(&rt.store, net::KEY_MODE).await.unwrap().as_deref(), Some("off"), "the key is written once");
        rt.shutdown().await;

        for chosen in [net::NetMode::On, net::NetMode::Off, net::NetMode::Auto] {
            let rt = MessengerRuntime::start(cfg.clone(), secrets.clone()).await.unwrap();
            settings::set(&rt.store, net::KEY_MODE, chosen.as_str()).await.unwrap();
            rt.shutdown().await;
            let (rt, mode) = start_net_mode(&cfg, &secrets).await;
            assert_eq!(mode, chosen, "a choice stays over a start");
            rt.shutdown().await;
        }
    }

    #[tokio::test]
    async fn the_bridge_asks_nothing_with_own_or_no_servers() {
        use crate::ServersMode;
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        for servers in [Some(ServersMode::Own), None] {
            match servers {
                Some(mode) => rt.relays.set_servers_mode(mode).await.unwrap(),
                None => settings::delete(&rt.store, relays::KEY_MODE).await.unwrap(),
            }
            for mode in [net::NetMode::Off, net::NetMode::On, net::NetMode::Auto] {
                settings::set(&rt.store, net::KEY_MODE, mode.as_str()).await.unwrap();
                let err = rt.net_check().await.unwrap_err().to_string();
                assert!(err.contains("net_unavailable_own_servers"), "{err}");
                assert!(rt.net_trouble().await.unwrap().is_none());
                let heard = UiEvent {
                    name: "error".into(),
                    payload: serde_json::json!({ "family": "media", "error": "err.network" }),
                };
                rt.net_heard(&heard).await;
                rt.net_watch().await.unwrap();
                rt.net_tick().await.unwrap();
                for next in [net::NetMode::Auto, net::NetMode::On, net::NetMode::Off] {
                    let status = rt.net_set_mode(next).await.unwrap();
                    assert_eq!(status.mode, next, "the choice is kept");
                    assert!(!status.available && !status.active);
                }
                assert_eq!(rt.net.asked(), 0, "{servers:?} {mode:?}: nothing was asked");
            }
        }
        rt.shutdown().await;
    }

    /// The diagnosis of the network with the user's own servers, or none
    /// chosen: the choices and empty lists; no host of the project, no
    /// registry, no bridge and no call node is asked, a bridge known or not.
    #[tokio::test]
    async fn the_diagnosis_asks_nothing_with_own_or_no_servers() {
        use crate::ServersMode;
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        rt.net_bridge_add(&format!("203.0.113.7:443#{}", "9c".repeat(32))).await.unwrap();
        for (servers, word) in [(Some(ServersMode::Own), "own"), (None, "unchosen")] {
            match servers {
                Some(mode) => rt.relays.set_servers_mode(mode).await.unwrap(),
                None => settings::delete(&rt.store, relays::KEY_MODE).await.unwrap(),
            }
            let d = rt.net_diagnose().await.unwrap();
            assert_eq!(serde_json::to_value(d.servers_mode).unwrap(), serde_json::json!(word));
            assert_eq!(d.v, net::DIAGNOSIS_VERSION);
            assert!(d.direct.is_empty() && d.canary.is_none() && d.bridges.is_empty() && d.calls.is_empty(), "{d:?}");
            assert!(!d.active && d.bridge_in_use.is_none());
            assert_eq!(rt.net.asked(), 0, "{servers:?}: nothing was asked");
        }
        rt.shutdown().await;
    }

    /// The key went and another one came: the chats, the contacts and the
    /// files of the identity before are gone before the new one's session;
    /// the same key imported again finds them (the demo data, a reset of
    /// the lock, «delete the key»).
    #[tokio::test]
    async fn another_identity_starts_with_nothing_of_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        rt.refresh_signer().await.unwrap();
        rt.dm_send_text(&Keys::generate().public_key().to_hex(), "hello", None).await.unwrap();
        rt.contact_add(&Keys::generate().public_key().to_hex(), Some("Bob")).await.unwrap();
        let file = rt.media.cache_dir().join("ab".repeat(32)).join("photo.jpg");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"jpeg").unwrap();
        let avatar = rt.config().avatars_dir().join(format!("{}.jpg", "cd".repeat(32)));
        std::fs::create_dir_all(rt.config().avatars_dir()).unwrap();
        std::fs::write(&avatar, b"jpeg").unwrap();
        let backup = rt.identity().export_ncryptsec("pw-b").await.unwrap();
        let chats = rt.dm().list_chats(true).await.unwrap().len();
        let contacts = rt.contacts().list().await.unwrap().len();
        assert!(chats > 0 && contacts > 0);

        // The same key again: everything stays.
        rt.identity().delete().await.unwrap();
        rt.refresh_signer().await.unwrap();
        rt.identity().import_ncryptsec(&backup, "pw-b").await.unwrap();
        rt.refresh_signer().await.unwrap();
        assert_eq!(rt.dm().list_chats(true).await.unwrap().len(), chats);
        assert_eq!(rt.contacts().list().await.unwrap().len(), contacts);
        assert!(file.exists() && avatar.exists());

        // Another key: nothing of the one before.
        rt.identity().delete().await.unwrap();
        rt.refresh_signer().await.unwrap();
        let mut events = rt.ui_events();
        rt.identity().create("pw").await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        assert!(rt.dm().list_chats(true).await.unwrap().is_empty());
        assert!(rt.contacts().list().await.unwrap().is_empty());
        assert!(!file.exists() && !avatar.exists());
        assert!(rt.media.cache_dir().exists(), "the folder of the cache stays");
        let mut told = Vec::new();
        while let Ok(e) = events.try_recv() {
            told.push(e.name);
        }
        assert!(told.iter().any(|n| n == messenger_dm::UI_EVENT_CHATS_UPDATED), "{told:?}");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn locked_secret_store_is_reported_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::locked()))
            .await
            .unwrap();
        assert!(!rt.status().await.unwrap().secrets_unlocked);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn session_follows_identity_and_lock_state() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(cfg, secrets.clone()).await.unwrap();
        // Keep the test offline: sends fail fast instead of waiting for relays.
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        assert!(!rt.refresh_signer().await.unwrap(), "nothing to do without identity");
        assert!(matches!(rt.dm_send_text(&"ab".repeat(32), "x", None).await, Err(MessengerError::NotLoggedIn)));

        let created = crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap(), "session started with the new key");
        assert!(rt.status().await.unwrap().session_active);
        assert_eq!(rt.session_pubkey().await.unwrap(), created.pubkey);
        assert!(!rt.refresh_signer().await.unwrap(), "idempotent");

        // Sending queues the wrap; relays may be unreachable in tests, the
        // outbox keeps it either way.
        let peer = Keys::generate().public_key().to_hex();
        let sent = rt.dm_send_text(&peer, "hello", None).await.unwrap();
        let id = sent.id.clone();
        assert_eq!(rt.dm().list_chats(false).await.unwrap().len(), 1);
        assert_eq!(rt.dm_edit(&id, "hello!").await.unwrap().text.as_deref(), Some("hello!"));
        rt.dm_delete(&id, true).await.unwrap();
        assert!(rt.dm().message(&id).await.unwrap().unwrap().deleted);
        assert!(!id.is_empty());
        assert!(rt.dm_send_text("not a key", "x", None).await.is_err());

        // Contacts and own profile round-trip through the runtime.
        let bob = Keys::generate();
        let c = rt.contact_add(&bob.public_key().to_hex(), Some("Bob")).await.unwrap();
        assert_eq!(c.nickname.as_deref(), Some("Bob"));
        assert!(rt.contact_add(created.pubkey.as_hex(), None).await.is_err(), "no self-contact");
        let me = rt.publish_own_profile(&ProfileInput { name: Some("alice".into()), ..Default::default() }).await.unwrap();
        assert_eq!(me.name.as_deref(), Some("alice"));
        assert_eq!(rt.my_profile().await.unwrap().unwrap().pubkey, created.pubkey.as_hex());
        rt.contact_set_followed(&PubKey::parse(&bob.public_key().to_hex()).unwrap(), true).await.unwrap();
        assert!(rt.contacts().list().await.unwrap()[0].followed);
        assert!(rt.verify_nip05(&PubKey::parse(&bob.public_key().to_hex()).unwrap()).await.is_err(), "no profile yet");

        secrets.set_unlocked(false);
        assert!(rt.refresh_signer().await.unwrap(), "locked secrets stop the session");
        assert!(!rt.status().await.unwrap().session_active);

        secrets.set_unlocked(true);
        assert!(rt.refresh_signer().await.unwrap());
        rt.identity().delete().await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        assert!(!rt.status().await.unwrap().session_active);
        rt.shutdown().await;
    }

    // ─── Who is followed: chat peers, not only the book ─────────────────────

    use messenger_core::inbound::Envelope as WireEnvelope;
    use messenger_core::{Context, DmInbound, EventSource, RelayUrl, Timestamp};
    use messenger_transport::{RelayConfig, RelayPool};
    use nostr_sdk::local_relay::LocalRelay;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static NEXT_RUMOR: AtomicU64 = AtomicU64::new(1);

    /// A rumor from `sender` to `to` at `at`, as ingress hands it to the DM service.
    pub(crate) fn dm_inbound(sender: &PubKey, to: &PubKey, content: String, at: i64) -> DmInbound {
        let n = NEXT_RUMOR.fetch_add(1, Ordering::SeqCst);
        DmInbound {
            envelope: WireEnvelope {
                wire_id: EventId::parse(&format!("{:064x}", n << 1)).unwrap(),
                source: EventSource::Relay { url: RelayUrl::parse("wss://r.example").unwrap() },
                wire_created_at: Timestamp(at),
            },
            rumor_id: EventId::parse(&format!("{:064x}", (n << 1) | 1)).unwrap(),
            sender: sender.clone(),
            recipients: vec![to.clone()],
            created_at: Timestamp(at),
            content,
            reply_to: None,
            rumor_kind: 14,
            srv: None,
            hybrid: false,
        }
    }

    /// The context of a session of `me` that began just before `now`.
    pub(crate) fn ctx_of(me: &PubKey, now: i64) -> Context {
        Context { my_pubkey: me.clone(), session_started_at: Timestamp(now - 10), clock: Arc::new(SystemClock) }
    }

    pub(crate) fn pk_of(k: &Keys) -> PubKey {
        PubKey::parse(&k.public_key().to_hex()).unwrap()
    }

    /// Until every relay of `pool` is connected: an upper bound on the
    /// setup of a test (a loaded host takes long over the first link), not
    /// an assertion on timing; it returns as soon as they are.
    async fn connected(pool: &RelayPool) {
        for _ in 0..300 {
            if pool.status().await.relays.iter().all(|r| r.state == RelayState::Connected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the local relay was not reached");
    }

    /// A runtime with a session on one local relay of its own.
    async fn on_a_local_relay() -> (tempfile::TempDir, LocalRelay, MessengerRuntime, PubKey) {
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().add_user(&url, None).await.unwrap();
        rt.servers_use_own().await.unwrap();
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        connected(&*rt.relays().pool().await).await;
        let me = rt.session_pubkey().await.unwrap();
        (dir, relay, rt, me)
    }

    /// `who` publishes a kind 0 named `name` to `relay`.
    async fn publish_name(relay: &LocalRelay, who: &Keys, name: &str) {
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        connected(&pool).await;
        let event = EventBuilder::new(Kind::Metadata, serde_json::json!({ "name": name }).to_string()).finalize(who).unwrap();
        let event = WireEvent { id: EventId::parse(&event.id.to_hex()).unwrap(), json: serde_json::to_value(&event).unwrap() };
        pool.send(Outbound::PublishOwn { event }).await.unwrap();
        pool.shutdown().await;
    }

    /// The name the cache has for `pk` once it is `want`, or after 5 s whatever it is.
    async fn name_when(rt: &MessengerRuntime, pk: &PubKey, want: &str) -> Option<String> {
        let mut name = None;
        for _ in 0..50 {
            name = rt.profiles().get(pk).await.unwrap().and_then(|p| p.name);
            if name.as_deref() == Some(want) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        name
    }

    // ─── Servers: a private server hears only what names it ─────────────────

    /// The events of `author` one relay holds, read by a pool of its own.
    async fn events_on(url: &str, author: &PubKey) -> Vec<serde_json::Value> {
        let pool = RelayPool::new(None);
        let url = RelayUrl::parse(url).unwrap();
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        connected(&pool).await;
        let filter = messenger_core::outbound::Filter(serde_json::json!({ "authors": [author.as_hex()] }));
        let found = pool.fetch(&filter, &messenger_core::Scope::Own, Duration::from_secs(3)).await.unwrap();
        pool.shutdown().await;
        found
    }

    /// The relays an inbox relay list (kind 10050) names.
    fn inbox_relays(list: &serde_json::Value) -> Vec<String> {
        list["tags"].as_array().unwrap().iter().filter(|t| t[0] == "relay").map(|t| t[1].as_str().unwrap().to_string()).collect()
    }

    /// A runtime on a relay of its own (the home set) and a private server
    /// put in as the card of a later stage will: the home relay gets a home
    /// server row; each server gets the inbox list that names it alone; a
    /// wrap to me on the private relay comes in by the private server's own
    /// subscription; a group of the private server publishes there, and
    /// nothing of mine but its own inbox list lands on it.
    #[tokio::test]
    async fn a_private_server_hears_only_what_names_it() {
        use messenger_store::{groups as group_repo, relays as relay_repo, servers};
        let home = messenger_testkit::local_relay().await;
        let home_url = home.url().await.as_str_without_trailing_slash().to_string();
        let private = messenger_testkit::local_relay().await;
        let private_url = private.url().await.as_str_without_trailing_slash().to_string();

        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = MessengerRuntime::start(cfg, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().add_user(&home_url, None).await.unwrap();
        rt.servers_use_own().await.unwrap();
        let homes = servers::home(rt.store()).await.unwrap();
        assert_eq!(homes.iter().map(|s| s.relay_url.as_str()).collect::<Vec<_>>(), vec![home_url.as_str()], "a home row per relay");
        assert_eq!(homes[0].id, servers::id_of(&home_url));

        let server = servers::ServerRow {
            id: String::new(),
            kind: servers::KIND_PRIVATE.into(),
            name: Some("Мой".into()),
            relay_url: private_url.clone(),
            relay_key: None,
            media_url: None,
            call_node: None,
            push_mode: servers::PUSH_OFF.into(),
            source: Some("card".into()),
            added_at: 0,
            access: "open".into(),
        };
        let id = servers::put(rt.store(), &server).await.unwrap();
        relay_repo::upsert(
            rt.store(),
            &relay_repo::RelayUpsert {
                url: private_url.clone(),
                relay_id: None,
                source: "server".into(),
                regions: vec![],
                read: true,
                write: true,
                enabled: true,
                auth_type: None,
                auth_secret: None,
                server_id: Some(id.clone()),
            },
            true,
        )
        .await
        .unwrap();
        rt.relays().reload().await.unwrap();
        assert_eq!(servers::home(rt.store()).await.unwrap().len(), 1, "the private relay makes no home row");
        let configured = rt.relays().pool().await.configured();
        assert_eq!(configured.iter().find(|c| c.url.as_str() == private_url).unwrap().server_id.as_deref(), Some(id.as_str()));

        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        connected(&*rt.relays().pool().await).await;
        let me = rt.session_pubkey().await.unwrap();

        // Each server its own inbox list, naming itself alone.
        let mut lists = (Vec::new(), Vec::new());
        for _ in 0..50 {
            lists = (events_on(&home_url, &me).await, events_on(&private_url, &me).await);
            let has = |v: &Vec<serde_json::Value>| v.iter().any(|e| e["kind"] == 10050);
            if has(&lists.0) && has(&lists.1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let list_of = |v: &Vec<serde_json::Value>| v.iter().find(|e| e["kind"] == 10050).cloned().expect("an inbox list");
        assert_eq!(inbox_relays(&list_of(&lists.0)), vec![home_url.clone()]);
        assert_eq!(inbox_relays(&list_of(&lists.1)), vec![private_url.clone()]);

        // A wrap to me on the private relay alone reaches ingress.
        let bob = Keys::generate();
        let wrapped = messenger_dm::wrap::wrap(&bob, &me, "on the private server", SystemClock.now().secs(), None).unwrap();
        let to_private = RelayPool::new(None);
        let url = RelayUrl::parse(&private_url).unwrap();
        to_private.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        connected(&to_private).await;
        assert!(to_private.send(Outbound::PublishOwn { event: wrapped.to_peer.clone() }).await.unwrap().is_delivered());
        to_private.shutdown().await;
        let mut arrived = false;
        for _ in 0..50 {
            if messenger_store::events_raw::contains(rt.store(), &wrapped.to_peer.id).await.unwrap() {
                arrived = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(arrived, "the private server's inbox is listened to");

        // A group of the private server publishes there, and not at home.
        let group = "a".repeat(64);
        group_repo::upsert(
            rt.store(),
            &group_repo::GroupRow {
                id: group.clone(),
                kind: "private".into(),
                name: "Team".into(),
                about: String::new(),
                picture: String::new(),
                relay_url: private_url.clone(),
                owner: me.as_hex().to_string(),
                membership: "joined".into(),
                my_role: Some("owner".into()),
                members: 1,
                link_epoch: 0,
                created_at: 0,
                updated_at: 0,
                needs_update: false,
            },
        )
        .await
        .unwrap();
        let keys = rt.session_keys().await.unwrap();
        let note = EventBuilder::new(Kind::from(1u16), "to the group").finalize(&keys).unwrap();
        let event = WireEvent { id: EventId::parse(&note.id.to_hex()).unwrap(), json: serde_json::to_value(&note).unwrap() };
        rt.outbox().enqueue(Outbound::PublishScoped { scope: messenger_core::Scope::Group { id: group }, event }).await.unwrap();
        rt.outbox().kick();
        let mut on_private = Vec::new();
        for _ in 0..50 {
            on_private = events_on(&private_url, &me).await;
            if on_private.iter().any(|e| e["kind"] == 1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let kinds: std::collections::BTreeSet<u64> = on_private.iter().filter_map(|e| e["kind"].as_u64()).collect();
        assert_eq!(kinds, [1, 10050].into_iter().collect(), "the group's note and the server's own inbox list, nothing else");
        assert!(!events_on(&home_url, &me).await.iter().any(|e| e["kind"] == 1), "the group's note is not at home");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn a_peer_known_only_from_a_chat_has_the_profile_followed() {
        let (_dir, relay, rt, me) = on_a_local_relay().await;
        let bob = Keys::generate();
        let bob_pk = pk_of(&bob);
        // The chat came with Bob's message; he is a contact on my phone, not here.
        let now = SystemClock.now().secs();
        let hi = dm_inbound(&bob_pk, &me, messenger_core::Envelope::text("hi").encode(), now);
        rt.dm().apply_inbound(hi, &ctx_of(&me, now)).await.unwrap();
        assert!(!rt.contacts().is_contact(&bob_pk).await.unwrap());

        // What a start subscribes.
        assert!(rt.meta.peers(&me).await.unwrap().contains(&bob_pk), "profiles and inbox relays of chat peers too");
        rt.resubscribe_meta().await.unwrap();
        publish_name(&relay, &bob, "Bob v2").await;
        assert_eq!(name_when(&rt, &bob_pk, "Bob v2").await.as_deref(), Some("Bob v2"));
        assert_eq!(rt.dm().open_chat(&bob_pk).await.unwrap().title, "Bob v2");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn the_contacts_come_first_and_the_chats_fill_up_to_the_cap() {
        let (_dir, _relay, rt, me) = on_a_local_relay().await;
        let carol = pk_of(&Keys::generate());
        rt.contacts().add(&me, carol.as_hex(), None).await.unwrap();
        let now = SystemClock.now().secs();
        for _ in 0..groups::MAX_PROFILE_AUTHORS {
            // Approved on another device, which this book did not follow:
            // a chat peer, not a contact here. (Strangers would not do: the
            // queue of requests holds `MAX_REQUESTS` and lets the oldest go.)
            let peer = pk_of(&Keys::generate());
            approved_elsewhere(&rt, &peer).await;
            rt.dm().apply_inbound(dm_inbound(&peer, &me, messenger_core::Envelope::text("hi").encode(), now), &ctx_of(&me, now)).await.unwrap();
        }
        let peers = rt.meta.peers(&me).await.unwrap();
        assert_eq!(peers.len(), groups::MAX_PROFILE_AUTHORS);
        assert_eq!(&peers[..2], &[carol, me]);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn opening_a_chat_asks_for_the_peers_profile_again() {
        let (_dir, relay, rt, me) = on_a_local_relay().await;
        let bob = Keys::generate();
        let bob_pk = pk_of(&bob);
        // The start has settled (history synced) when the chat comes in, and
        // nothing hands its event to the follower: nobody follows Bob, and
        // the name known is an old one.
        settled(&rt).await;
        let now = SystemClock.now().secs();
        let hi = dm_inbound(&bob_pk, &me, messenger_core::Envelope::text("hi").encode(), now);
        rt.dm().apply_inbound(hi, &ctx_of(&me, now)).await.unwrap();
        rt.profiles().apply_event(&bob_pk, Timestamp(now - 100), r#"{"name":"Bob v1"}"#).await.unwrap();
        publish_name(&relay, &bob, "Bob v2").await;
        // Nobody asked: the follower sends only for a reason handed to it,
        // and this test hands it none, so Bob is not among whom it follows;
        // no wait for a request that might come.
        assert!(!rt.meta.followed().contains(bob_pk.as_hex()), "nobody follows Bob");
        assert_eq!(rt.profiles().get(&bob_pk).await.unwrap().unwrap().name.as_deref(), Some("Bob v1"), "nobody asked");

        rt.chat_open(bob_pk.as_hex()).await.unwrap();
        assert_eq!(name_when(&rt, &bob_pk, "Bob v2").await.as_deref(), Some("Bob v2"));
        rt.shutdown().await;
    }

    /// A relation approved by me, as a copy of my other device's accept
    /// leaves it, without the address book of this device following it.
    async fn approved_elsewhere(rt: &MessengerRuntime, peer: &PubKey) {
        messenger_store::dm_relations::put(
            rt.store(),
            &messenger_store::dm_relations::RelationRow {
                peer_pubkey: peer.as_hex().to_string(),
                server_id: String::new(),
                my_contact: "approved".into(),
                blocked: false,
                peer_signal: "approved".into(),
                was_ever_mutual: true,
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
    }

    /// What the session's follower of profiles did, once what a start sent has settled.
    async fn settled(rt: &MessengerRuntime) -> u64 {
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        rt.meta.sent()
    }

    #[tokio::test]
    async fn a_contact_my_other_device_approves_mid_session_has_the_profile_followed() {
        let (_dir, relay, rt, me) = on_a_local_relay().await;
        rt.dm().set_gate(true);
        let bob = Keys::generate();
        let bob_pk = pk_of(&bob);
        publish_name(&relay, &bob, "Bob").await;
        let before = settled(&rt).await;
        // Bob asked while the app ran; my phone accepted, this device hears its copy.
        let now = SystemClock.now().secs();
        let ctx = ctx_of(&me, now);
        let control = |a: &str| messenger_core::Envelope::control(a).encode();
        rt.dm().apply_inbound(dm_inbound(&bob_pk, &me, messenger_core::Envelope::text("hi").encode(), now - 2), &ctx).await.unwrap();
        rt.dm().apply_inbound(dm_inbound(&bob_pk, &me, control("dm_accept"), now - 1), &ctx).await.unwrap();
        assert!(!rt.meta.followed().contains(bob_pk.as_hex()), "not followed yet");
        let fx = rt.dm().apply_inbound(dm_inbound(&me, &bob_pk, control("dm_accept"), now), &ctx).await.unwrap();
        // As ingress hands the effects of my own copy to the session's sink.
        let sink = RuntimeSink { pool: rt.relays.pool().await, outbox: rt.outbox.clone(), ui: rt.ui.clone() };
        for e in fx {
            if let messenger_core::Effect::Emit(ev) = e {
                messenger_ingress::EffectSink::emit(&sink, ev);
            }
        }
        assert!(rt.contacts().is_contact(&bob_pk).await.unwrap());

        assert_eq!(name_when(&rt, &bob_pk, "Bob").await.as_deref(), Some("Bob"), "his profile is asked in the same session");
        assert!(rt.meta.followed().contains(bob_pk.as_hex()), "in the next SUB_PROFILES");
        assert_eq!(rt.meta.sent(), before + 1);
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn a_burst_of_new_peers_costs_one_subscribe() {
        let (_dir, _relay, rt, me) = on_a_local_relay().await;
        let before = settled(&rt).await;
        let mut peers = Vec::new();
        for _ in 0..30 {
            let pk = pk_of(&Keys::generate());
            rt.contacts().add(&me, pk.as_hex(), None).await.unwrap();
            let _ = rt.ui.send(messenger_dm::contacts_updated(Some(&pk)));
            peers.push(pk);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = rt.ui.send(UiEvent { name: session::UI_EVENT_HISTORY_SYNCED.into(), payload: serde_json::json!({}) });
        assert_eq!(settled(&rt).await, before + 1, "one REQ for the whole burst");
        let followed = rt.meta.followed();
        assert!(peers.iter().all(|p| followed.contains(p.as_hex())));
        // Nothing new: nothing sent.
        let _ = rt.ui.send(UiEvent { name: session::UI_EVENT_HISTORY_SYNCED.into(), payload: serde_json::json!({}) });
        let _ = rt.ui.send(messenger_dm::contacts_updated(Some(&peers[0])));
        assert_eq!(settled(&rt).await, before + 1);
        rt.shutdown().await;
    }

    // ─── The list first: the snapshot of my relations ───────────────────────

    /// A device's folder and its secrets (in memory: kept to open it again).
    type Folder = (tempfile::TempDir, Arc<MemorySecretStore>);

    /// A device of the key `nsec` on `relay`: a fresh one in a new folder,
    /// or the one of `folder` again. The page's events are listened to from
    /// before the session, so what the start tells is not missed.
    async fn device_on(relay: &LocalRelay, nsec: &str, folder: Option<Folder>) -> (Folder, MessengerRuntime, broadcast::Receiver<UiEvent>) {
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let fresh = folder.is_none();
        let (dir, secrets) = folder.unwrap_or_else(|| (tempfile::tempdir().unwrap(), Arc::new(MemorySecretStore::unlocked())));
        let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
        let ui = rt.ui_events();
        if fresh {
            rt.relays().add_user(&url, None).await.unwrap();
            rt.servers_use_own().await.unwrap();
            rt.identity().import_nsec(nsec).await.unwrap();
            assert!(rt.refresh_signer().await.unwrap());
        }
        assert!(rt.session_pubkey().await.is_some());
        ((dir, secrets), rt, ui)
    }

    /// The reading of my list at the start of a session, or a panic after `secs`.
    async fn list_read(ui: &mut broadcast::Receiver<UiEvent>, secs: u64) -> serde_json::Value {
        loop {
            let ev = event_named(ui, relations::UI_EVENT_RELATIONS, secs).await;
            if ev.payload["start"] == true {
                return ev.payload;
            }
        }
    }

    /// The next event named `name`, or a panic after `secs`.
    async fn event_named(ui: &mut broadcast::Receiver<UiEvent>, name: &str, secs: u64) -> UiEvent {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
        loop {
            match tokio::time::timeout_at(deadline, ui.recv()).await {
                Ok(Ok(ev)) if ev.name == name => return ev,
                Ok(Ok(_)) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(broadcast::error::RecvError::Closed)) => panic!("the page's channel closed before {name}"),
                Err(_) => panic!("no {name} within {secs} s"),
            }
        }
    }

    /// `who` writes `text` to `me` at `at`, as the relay has it before any
    /// device of mine is on: the id of the wrap.
    async fn stranger_wrote(relay: &LocalRelay, who: &Keys, me: &PubKey, text: &str, at: i64) -> EventId {
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        connected(&pool).await;
        let w = messenger_dm::wrap::wrap_as(who, me, &messenger_core::Envelope::text(text).encode(), at, None, messenger_dm::wrap::Wake::Peer).unwrap();
        let id = w.to_peer.id.clone();
        pool.send(Outbound::PublishOwn { event: w.to_peer }).await.unwrap();
        pool.shutdown().await;
        id
    }

    /// Until the ingress of `rt` has applied every event of `ids`: the
    /// history is synced once the relays answered, and what they sent may
    /// still be on its way through the loop.
    async fn applied(rt: &MessengerRuntime, ids: &[EventId]) {
        for _ in 0..600 {
            let mut all = true;
            for id in ids {
                all &= messenger_store::events_raw::contains(rt.store(), id).await.unwrap();
            }
            if all {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the history was not applied within 30 s");
    }

    /// Until `rt` published revision `rev` of its list and the outbox is empty.
    async fn published(rt: &MessengerRuntime, rev: &str) {
        // Three looks in a row: the revision is counted before its events
        // are in the outbox, and one look can fall between the two.
        let mut steady = 0;
        for _ in 0..300 {
            let at_rev = settings::get(rt.store(), messenger_dm::snapshot::KEY_REV).await.unwrap().as_deref() == Some(rev);
            let drained = messenger_store::outbox::due(rt.store(), i64::MAX / 4, 0).await.unwrap().is_empty();
            if at_rev && drained && !rt.dm().relations_owed().await.unwrap() {
                steady += 1;
                if steady == 3 {
                    return;
                }
            } else {
                steady = 0;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("revision {rev} was not published");
    }

    /// Until `rt` published a revision of at least `min` and stands there
    /// with the outbox empty: which one it is.
    async fn published_at_least(rt: &MessengerRuntime, min: u64) -> u64 {
        let (mut last, mut steady) = (0, 0);
        for _ in 0..300 {
            let rev: u64 = settings::get(rt.store(), messenger_dm::snapshot::KEY_REV).await.unwrap().and_then(|v| v.parse().ok()).unwrap_or(0);
            let drained = messenger_store::outbox::due(rt.store(), i64::MAX / 4, 0).await.unwrap().is_empty();
            if rev >= min && rev == last && drained && !rt.dm().relations_owed().await.unwrap() {
                steady += 1;
                if steady == 3 {
                    return rev;
                }
            } else {
                steady = 0;
            }
            last = rev;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no revision of {min} or more was published");
    }

    async fn visible(rt: &MessengerRuntime, peer: &PubKey) -> usize {
        // The texts; not the system line of a request accepted.
        rt.dm().messages(&messenger_store::chats::dm_chat_id(peer.as_hex(), None), None, 50).await.unwrap().iter().filter(|m| m.content_type != "system").count()
    }

    #[tokio::test]
    async fn a_fresh_device_reads_my_list_before_its_history_and_follows_it_live() {
        let relay = messenger_testkit::local_relay().await;
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let me = pk_of(&keys);
        let (spammer, friend, quiet) = (Keys::generate(), Keys::generate(), Keys::generate());
        let (spammer_pk, friend_pk, quiet_pk) = (pk_of(&spammer), pk_of(&friend), pk_of(&quiet));
        // Before any device of mine: a stranger wrote three times, a friend twice.
        let t = SystemClock.now().secs() - 600;
        let mut wrote = Vec::new();
        for i in 0..3 {
            wrote.push(stranger_wrote(&relay, &spammer, &me, &format!("buy {i}"), t + i).await);
        }
        wrote.push(stranger_wrote(&relay, &friend, &me, "hi", t + 10).await);
        wrote.push(stranger_wrote(&relay, &friend, &me, "it's me", t + 11).await);

        // The first device: no list on the relay yet, which the relay said
        // (EOSE), and nothing to say, so it publishes none; then it blocks
        // the stranger and adds the friend quietly.
        let (dir1, rt1, mut ui1) = device_on(&relay, &nsec, None).await;
        let told = list_read(&mut ui1, 30).await;
        assert_eq!((told["rev"].as_u64(), told["complete"].as_bool()), (None, Some(false)), "nothing on the relay");
        assert_eq!(rt1.dm().relations_known(), messenger_dm::RelationsKnown::No);
        assert!(rt1.dm().relations_heard(), "the relay answered");
        event_named(&mut ui1, session::UI_EVENT_HISTORY_SYNCED, 30).await;
        rt1.dm_act(spammer_pk.as_hex(), Action::Block).await.unwrap();
        rt1.dm_act(friend_pk.as_hex(), Action::Request).await.unwrap();
        let rev = published_at_least(&rt1, 1).await;
        rt1.shutdown().await;

        // A fresh device of the same key: the list comes before the history,
        // so the stranger's messages meet the block and the friend's land in
        // a full chat, without a copy of any signal (there was none).
        let (_dir2, rt2, mut ui2) = device_on(&relay, &nsec, None).await;
        let told = list_read(&mut ui2, 30).await;
        assert_eq!((told["rev"].as_u64(), told["complete"].as_bool()), (Some(rev), Some(true)));
        assert_eq!(rt2.dm().relations_known(), messenger_dm::RelationsKnown::Complete);
        event_named(&mut ui2, session::UI_EVENT_HISTORY_SYNCED, 30).await;
        applied(&rt2, &wrote).await;
        let spam = rt2.dm_relation(spammer_pk.as_hex()).await.unwrap();
        assert!(spam.blocked);
        assert_eq!(visible(&rt2, &spammer_pk).await, 0, "a blocked stranger's old history is dropped");
        let fr = rt2.dm_relation(friend_pk.as_hex()).await.unwrap();
        assert_eq!((fr.my_contact.as_str(), fr.mode.as_str()), ("approved", "full_chat"));
        assert_eq!(visible(&rt2, &friend_pk).await, 2, "a quietly added contact's history is a chat");
        assert!(rt2.contacts().is_contact(&friend_pk).await.unwrap(), "the book follows the list");
        // The first device took its first history unjudged (a fresh
        // database), so its list had no word of the friend's will; this one
        // read the friend's texts against the list and learned it: the list
        // owes that, and this device tells it.
        assert_eq!(fr.peer_signal, "approved");
        let told_by_me = published_at_least(&rt2, rev + 1).await;

        // Live: the first device is back and adds somebody quietly; the
        // second sees it without a restart, by the snapshot alone.
        let (_dir1, rt1, _ui1) = device_on(&relay, &nsec, Some(dir1)).await;
        rt1.dm_act(quiet_pk.as_hex(), Action::Request).await.unwrap();
        let live = published_at_least(&rt1, told_by_me + 1).await;
        let told = loop {
            let ev = event_named(&mut ui2, relations::UI_EVENT_RELATIONS, 30).await;
            if ev.payload["rev"].as_u64() == Some(live) {
                break ev;
            }
        };
        assert_eq!((told.payload["rev"].as_u64(), told.payload["start"].as_bool(), told.payload["changed"].as_u64()), (Some(live), Some(false), Some(1)));
        let q = rt2.dm_relation(quiet_pk.as_hex()).await.unwrap();
        assert_eq!(q.my_contact, "approved");
        assert!(rt2.contacts().is_contact(&quiet_pk).await.unwrap());
        assert!(!rt2.dm().relations_owed().await.unwrap(), "a copy is no decision");
        rt1.shutdown().await;
        rt2.shutdown().await;
    }

    /// A group made on one device is on a fresh device of the same key,
    /// named by the welcome to myself it was made with: the list carries
    /// that welcome's id, the fresh device sends no welcome anew.
    #[tokio::test]
    async fn a_fresh_device_is_in_my_groups_by_the_welcome_my_list_names() {
        let relay = messenger_testkit::local_relay().await;
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let (_dir1, rt1, mut ui1) = device_on(&relay, &nsec, None).await;
        list_read(&mut ui1, 30).await;
        event_named(&mut ui1, session::UI_EVENT_HISTORY_SYNCED, 30).await;
        let g = rt1.group_create(messenger_groups::GroupKind::Private, "Family", "", true, None).await.unwrap();
        let wrap = messenger_store::groups::self_welcome(rt1.store(), &g.id).await.unwrap().expect("named at the creation");
        for _ in 0..300 {
            let drained = messenger_store::outbox::due(rt1.store(), i64::MAX / 4, 0).await.unwrap().is_empty();
            if drained && !rt1.dm().relations_owed().await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        rt1.shutdown().await;

        let (_dir2, rt2, mut ui2) = device_on(&relay, &nsec, None).await;
        list_read(&mut ui2, 30).await;
        for _ in 0..300 {
            if rt2.group_list().await.unwrap().iter().any(|v| v.id == g.id && v.membership == "joined") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(rt2.group_list().await.unwrap().iter().any(|v| v.id == g.id && v.membership == "joined"), "the group came");
        assert_eq!(messenger_store::groups::self_welcome(rt2.store(), &g.id).await.unwrap(), Some(wrap), "its own welcome names it");
        rt2.shutdown().await;
    }

    /// A page of revision `rev` naming `peer` as approved, under `.1` on
    /// `relay`, dated `at`: what a relay still holds from a revision the
    /// newer one outgrew.
    async fn stale_page_on(relay: &LocalRelay, keys: &Keys, rev: u64, peer: &PubKey, at: i64) -> EventId {
        let me = keys.public_key();
        let plain = serde_json::json!({ "v": 1, "rev": rev, "peers": [[peer.as_hex(), "a", 0, 1_700_000_000]] }).to_string();
        let content = nostr::nips::nip44::encrypt(keys.secret_key(), &me, plain, nostr::nips::nip44::Version::V2).unwrap();
        let event = EventBuilder::new(Kind::from(messenger_core::relations::KIND_RELATIONS), content)
            .tag(Tag::identifier(messenger_core::relations::relations_d(1)))
            .custom_created_at(nostr::types::Timestamp::from_secs(at as u64))
            .finalize(keys)
            .unwrap();
        let id = EventId::parse(&event.id.to_hex()).unwrap();
        let url = RelayUrl::parse(relay.url().await.as_str_without_trailing_slash()).unwrap();
        let pool = RelayPool::new(None);
        pool.set_relays(vec![RelayConfig { url, read: true, write: true, api_key: None, server_id: None }]).await.unwrap();
        connected(&pool).await;
        pool.send(Outbound::PublishOwn { event: WireEvent { id: id.clone(), json: serde_json::to_value(&event).unwrap() } }).await.unwrap();
        pool.shutdown().await;
        id
    }

    #[tokio::test]
    async fn a_page_of_an_older_revision_the_relay_still_holds_is_not_the_list() {
        let relay = messenger_testkit::local_relay().await;
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let (friend_pk, gone_pk) = (pk_of(&Keys::generate()), pk_of(&Keys::generate()));
        // A revision fitting its header: the relay is told of no page.
        let (_dir1, rt1, mut ui1) = device_on(&relay, &nsec, None).await;
        list_read(&mut ui1, 30).await;
        rt1.dm_act(friend_pk.as_hex(), Action::Request).await.unwrap();
        let rev = published_at_least(&rt1, 1).await;
        rt1.shutdown().await;

        // A fresh device fetches the header (one event) and then follows
        // the list live. A page `.1` of the revision before — what a relay still
        // holds from when a list was long, here put there after the start
        // so that the first device never saw it — comes alone through that
        // subscription: it is older than the revision just taken, so the
        // one it names stays nobody.
        let (_dir2, rt2, mut ui2) = device_on(&relay, &nsec, None).await;
        let told = list_read(&mut ui2, 30).await;
        assert_eq!((told["rev"].as_u64(), told["complete"].as_bool()), (Some(rev), Some(true)));
        event_named(&mut ui2, session::UI_EVENT_HISTORY_SYNCED, 30).await;
        let stale = stale_page_on(&relay, &keys, rev - 1, &gone_pk, SystemClock.now().secs() - 1_000).await;
        for _ in 0..300 {
            if messenger_store::events_raw::contains(rt2.store(), &stale).await.unwrap() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(messenger_store::events_raw::contains(rt2.store(), &stale).await.unwrap(), "the live subscription brought the old page");
        assert_eq!(rt2.dm_relation(friend_pk.as_hex()).await.unwrap().my_contact, "approved");
        assert_eq!(rt2.dm_relation(gone_pk.as_hex()).await.unwrap().my_contact, "none", "the old page is not the list");
        assert!(!rt2.contacts().is_contact(&gone_pk).await.unwrap());
        assert_eq!(settings::get(rt2.store(), messenger_dm::snapshot::KEY_REV).await.unwrap(), Some(rev.to_string()));
        rt2.shutdown().await;
    }

    #[tokio::test]
    async fn a_decision_owed_at_the_close_is_published_at_the_next_start() {
        let relay = messenger_testkit::local_relay().await;
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();
        let (dir, rt, mut ui) = device_on(&relay, &nsec, None).await;
        list_read(&mut ui, 20).await;
        rt.dm_act(pk_of(&Keys::generate()).as_hex(), Action::Request).await.unwrap();
        let rev = published_at_least(&rt, 1).await;
        // The app closed with a decision taken and not yet published: the
        // relay holds the same revision as this device (nothing behind by
        // its number), and the mark alone says that the list there is.
        settings::set(rt.store(), messenger_dm::snapshot::KEY_OWED, "1").await.unwrap();
        rt.shutdown().await;

        let (_dir, rt, _ui) = device_on(&relay, &nsec, Some(dir)).await;
        published(&rt, &(rev + 1).to_string()).await;
        rt.shutdown().await;
    }

    // ─── Delete for me: on all my devices ───────────────────────────────────

    use crate::session::RuntimeSink;
    use messenger_core::envelope::{KIND_OWN_RUMOR, T_OWN_HIDE};
    use messenger_core::RawEvent;
    use nostr::nips::nip17::PrivateDirectMessageBuilder;
    use nostr::nips::nip19::ToBech32;
    use nostr::nips::nip59::UnwrappedGift;

    /// One of my devices, kept off the network: a new key, or `nsec`.
    pub(crate) async fn device(nsec: Option<&str>) -> (tempfile::TempDir, MessengerRuntime, Arc<MemorySecretStore>, Keys) {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = MessengerRuntime::start(MessengerConfig::new(dir.path().join("messenger")), secrets.clone()).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        match nsec {
            Some(nsec) => {
                rt.identity().import_nsec(nsec).await.unwrap();
            }
            None => {
                crate::testing::log_in(&rt).await;
            }
        }
        assert!(rt.refresh_signer().await.unwrap());
        rt.dm().set_gate(false);
        let keys = rt.session_keys().await.unwrap();
        (dir, rt, secrets, keys)
    }

    /// `event` as `rt` hears it from a relay: the same classify and dispatch.
    async fn hear(rt: &MessengerRuntime, event: &nostr::prelude::Event) {
        let keys = rt.session_keys().await.unwrap();
        let ctx = Context { my_pubkey: pk_of(&keys), session_started_at: Timestamp(0), clock: Arc::new(SystemClock) };
        let sink = RuntimeSink { pool: rt.relays.pool().await, outbox: rt.outbox.clone(), ui: rt.ui.clone() };
        let raw = RawEvent {
            id: EventId::parse(&event.id.to_hex()).unwrap(),
            kind: event.kind.as_u16(),
            pubkey: PubKey::parse(&event.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(event.created_at.as_secs() as i64),
            json: serde_json::to_value(event).unwrap(),
            source: EventSource::Relay { url: RelayUrl::parse("wss://relay.example").unwrap() },
        };
        assert!(rt.dispatcher.dispatch(messenger_ingress::classify(&raw, Some(&keys), None), &ctx, &sink).await, "applied");
    }

    /// The `own.hide` notes `rt` queued for my other devices.
    async fn hide_notes(rt: &MessengerRuntime, me: &Keys) -> Vec<nostr::prelude::Event> {
        let mut out = Vec::new();
        for row in messenger_store::outbox::due(rt.store(), i64::MAX / 4, 0).await.unwrap() {
            let Ok(Outbound::PublishOwn { event }) = row.outbound() else { continue };
            let ev: nostr::prelude::Event = serde_json::from_value(event.json.clone()).unwrap();
            let Ok(u) = UnwrappedGift::from_gift_wrap(me, &ev) else { continue };
            if u.rumor.kind.as_u16() == KIND_OWN_RUMOR && messenger_core::Envelope::parse(&u.rumor.content).unwrap().t == T_OWN_HIDE {
                out.push(ev);
            }
        }
        out
    }

    /// The newest message of the direct chat with `peer`.
    async fn last_from(rt: &MessengerRuntime, peer: &Keys) -> MessageView {
        let chat = messenger_store::chats::dm_chat_id(&peer.public_key().to_hex(), None);
        rt.dm().messages(&chat, None, 50).await.unwrap().pop().expect("a message")
    }

    /// A message the push handler showed and left is in its chat before
    /// any relay answers, taken as history: the system told of it already,
    /// and the app does not again. It is taken once.
    #[tokio::test]
    async fn a_message_a_push_showed_is_in_its_chat_without_a_relay() {
        let (_d, rt, _, me) = device(None).await;
        let bob = Keys::generate();
        let wrap = PrivateDirectMessageBuilder::new(me.public_key(), "from the push").finalize(&bob).unwrap();
        let raw = RawEvent {
            id: EventId::parse(&wrap.id.to_hex()).unwrap(),
            kind: wrap.kind.as_u16(),
            pubkey: PubKey::parse(&wrap.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(wrap.created_at.as_secs() as i64),
            json: serde_json::to_value(&wrap).unwrap(),
            source: EventSource::Relay { url: RelayUrl::parse("wss://relay.example").unwrap() },
        };
        let inbox = rt.config().push_inbox_dir();
        assert!(messenger_ingress::push_inbox::keep(&inbox, &raw).unwrap());
        let mut ui = rt.ui_events();
        assert_eq!(rt.take_pushed().await, 1);
        let ev = event_named(&mut ui, messenger_dm::UI_EVENT_DM_MESSAGE, 10).await;
        assert_eq!(ev.payload["historical"], true);
        assert_eq!(last_from(&rt, &bob).await.text.as_deref(), Some("from the push"));
        assert_eq!(rt.take_pushed().await, 0, "taken once");
    }

    /// Row 188 of §11 of internal/pq-plan.md: the same on the device of
    /// the app ([`crate::testing::log_in_protected`]). The wrap the handler
    /// of the push left is a message of a peer in the hybrid form, sealed to
    /// the record of my account: taken in through the ingress, it opens
    /// with the secret of this device and is in its chat as history, once.
    #[tokio::test]
    async fn a_hybrid_message_a_push_showed_is_in_its_chat_on_the_device_of_the_app() {
        use crate::pqkeys::tests::{families::protected_on, friends};
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let (_d, rt, me) = protected_on(&[&url]).await;
        let bob = Keys::generate();
        friends(&rt, &pk_of(&bob)).await;
        let mine = rt.pq.mine().await.unwrap().expect("the record of my account is held");
        let seal = messenger_dm::SealTo { peer: Some(mine.key.clone()), me: None };
        let now = SystemClock.now().secs();
        let w = messenger_dm::wrap::wrap_as_to(&bob, &me, &messenger_core::Envelope::text("from the push").encode(), now, None, messenger_dm::wrap::Wake::Peer, &seal).unwrap();
        let wrap: nostr::prelude::Event = serde_json::from_value(w.to_peer.json.clone()).unwrap();
        assert!(messenger_giftwrap::is_hybrid(&wrap.content));
        let raw = RawEvent {
            id: w.to_peer.id.clone(),
            kind: wrap.kind.as_u16(),
            pubkey: PubKey::parse(&wrap.pubkey.to_hex()).unwrap(),
            created_at: Timestamp(wrap.created_at.as_secs() as i64),
            json: w.to_peer.json.clone(),
            source: EventSource::Relay { url: RelayUrl::parse("wss://relay.example").unwrap() },
        };
        assert!(messenger_ingress::push_inbox::keep(&rt.config().push_inbox_dir(), &raw).unwrap());
        let mut ui = rt.ui_events();
        assert_eq!(rt.take_pushed().await, 1);
        let ev = event_named(&mut ui, messenger_dm::UI_EVENT_DM_MESSAGE, 10).await;
        assert_eq!(ev.payload["historical"], true);
        let shown = last_from(&rt, &bob).await;
        assert_eq!((shown.text.as_deref(), shown.seal.as_deref()), (Some("from the push"), Some("hybrid")));
        assert_eq!(rt.take_pushed().await, 0, "taken once");
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn delete_for_me_reaches_my_other_devices_whatever_comes_first() {
        let (_a, laptop, _, me) = device(None).await;
        let nsec = me.secret_key().to_bech32().unwrap();
        let (_b, phone, _, _) = device(Some(&nsec)).await;
        let (_c, tablet, _, _) = device(Some(&nsec)).await;
        let bob = Keys::generate();
        let hi = PrivateDirectMessageBuilder::new(me.public_key(), "hi").finalize(&bob).unwrap();
        hear(&laptop, &hi).await;
        hear(&phone, &hi).await;
        let id = last_from(&laptop, &bob).await.id;
        assert_eq!(last_from(&phone, &bob).await.id, id, "one id on every device");

        laptop.dm_delete(&id, false).await.unwrap();
        assert!(laptop.dm().message(&id).await.unwrap().unwrap().deleted);
        let notes = hide_notes(&laptop, &me).await;
        assert_eq!(notes.len(), 1, "one note for my other devices");

        let mut ui = phone.ui.subscribe();
        hear(&phone, &notes[0]).await;
        assert!(phone.dm().message(&id).await.unwrap().unwrap().deleted, "gone on the phone too");
        let mut names = Vec::new();
        while let Ok(e) = ui.try_recv() {
            names.push(e.name);
        }
        assert!(names.iter().any(|n| n == messenger_dm::UI_EVENT_DM_UPDATED), "{names:?}");

        // The tablet hears the note first and the message after it.
        hear(&tablet, &notes[0]).await;
        hear(&tablet, &hi).await;
        assert!(tablet.dm().message(&id).await.unwrap().unwrap().deleted, "hidden as it comes");

        for rt in [laptop, phone, tablet] {
            rt.shutdown().await;
        }
    }

    /// Row 188 of §11 of internal/pq-plan.md: `delete_for_me_reaches_my_other_devices_whatever_comes_first`
    /// on two devices of one account of the app over a local relay: the
    /// laptop made the secret of the account and its record
    /// ([`crate::testing::log_in_protected`]), the phone holds the same
    /// secret, as a linked device does. A message of a peer comes to both
    /// in a hybrid wrap; deleted for me on the laptop, it is gone on the
    /// phone too, by one note to my devices in a hybrid wrap.
    #[tokio::test]
    async fn delete_for_me_on_the_devices_of_the_app_reaches_the_other_by_a_hybrid_note() {
        use crate::pqkeys::tests::{device_with_secret, families::protected_on, friends, ids, until, wraps_on, wraps_since};
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await.as_str_without_trailing_slash().to_string();
        let (_l, laptop, me) = protected_on(&[&url]).await;
        let keys = laptop.session_keys().await.unwrap();
        let pq = laptop.identity().pq().await.unwrap().unwrap();
        let (_p, phone) = device_with_secret(&url, &keys.secret_key().to_bech32().unwrap(), *pq.secret.to_bytes(), pq.generation).await;
        until("the phone is ready", || async { phone.pq_state().await.unwrap() == crate::pqkeys::PqState::Ready }).await;
        let (_b, bob, bob_pk) = protected_on(&[&url]).await;
        for rt in [&laptop, &phone] {
            friends(rt, &bob_pk).await;
        }
        friends(&bob, &me).await;
        let hi = bob.dm_send_text(me.as_hex(), "hi", None).await.unwrap();
        assert_eq!(hi.seal.as_deref(), Some("hybrid"));
        for rt in [&laptop, &phone] {
            until("the message is on each device", || async { rt.dm().message(&hi.id).await.unwrap().is_some() }).await;
        }
        let before = ids(&wraps_on(&url, &me).await);

        laptop.dm_delete(&hi.id, false).await.unwrap();
        assert!(laptop.dm().message(&hi.id).await.unwrap().unwrap().deleted);
        until("gone on the phone too", || async { phone.dm().message(&hi.id).await.unwrap().is_some_and(|m| m.deleted) }).await;
        let kem = pq.secret.kem();
        let mut notes = Vec::new();
        for e in wraps_since(&url, &me, &before).await {
            let opened = messenger_giftwrap::open(&keys, Some(&kem), &e).expect("a wrap to me opens with the secret");
            let note = messenger_core::Envelope::parse(&opened.rumor.content).unwrap();
            if opened.rumor.kind.as_u16() == KIND_OWN_RUMOR && note.t == T_OWN_HIDE {
                notes.push(opened.hybrid);
            }
        }
        assert_eq!(notes, vec![true], "one note to my devices, in a hybrid wrap");
        for rt in [laptop, phone, bob] {
            rt.shutdown().await;
        }
    }

    #[tokio::test]
    async fn delete_for_me_is_refused_without_a_session() {
        let (_a, laptop, secrets, me) = device(None).await;
        let bob = Keys::generate();
        let hi = PrivateDirectMessageBuilder::new(me.public_key(), "hi").finalize(&bob).unwrap();
        hear(&laptop, &hi).await;
        let id = last_from(&laptop, &bob).await.id;

        secrets.set_unlocked(false);
        assert!(laptop.refresh_signer().await.unwrap(), "locked: the session stops");
        assert!(matches!(laptop.dm_delete(&id, false).await, Err(MessengerError::NotLoggedIn)));
        assert!(!laptop.dm().message(&id).await.unwrap().unwrap().deleted, "not hidden here alone");
        assert!(hide_notes(&laptop, &me).await.is_empty());
        laptop.shutdown().await;
    }

    #[tokio::test]
    async fn the_pinned_bot_of_the_config_lands_in_its_chat_and_tells_the_module() {
        let bot = Keys::generate();
        let dir = tempfile::tempdir().unwrap();
        let config = MessengerConfig::new(dir.path().join("messenger")).with_bot(Some(&bot.public_key().to_hex()));
        let rt = MessengerRuntime::start(config, Arc::new(MemorySecretStore::unlocked())).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        servers::use_veydan_offline(&rt).await;
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        let me = rt.session_keys().await.unwrap();
        let chat = messenger_store::chats::dm_chat_id(&bot.public_key().to_hex(), None);

        // The gate is on, as in the app: a card and an alert in plain words
        // come through the whole chain into one chat, with no request.
        let mut ui = rt.ui.subscribe();
        let card = r#"{"v":1,"t":"recovery.requested","request_id":"9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c","expires_at":1791014145}"#;
        hear(&rt, &PrivateDirectMessageBuilder::new(me.public_key(), card).finalize(&bot).unwrap()).await;
        let shown = last_from(&rt, &bot).await;
        assert_eq!(shown.content_type, "bot_card");
        assert_eq!(
            shown.bot_card,
            Some(messenger_dm::BotCard::RecoveryRequested { request_id: Some("9c".repeat(16)), created_at: None, expires_at: Some(1_791_014_145) })
        );
        hear(&rt, &PrivateDirectMessageBuilder::new(me.public_key(), "eu-1: the disk is 91% full").finalize(&bot).unwrap()).await;
        let view = rt.dm().chat(&chat).await.unwrap().expect("the chat with the bot");
        assert_eq!((view.mode.as_str(), view.can_send, view.unread), ("full_chat", true, 2));
        let mut cards = Vec::new();
        while let Ok(e) = ui.try_recv() {
            if e.name == crate::cloudnotes::UI_EVENT_BOT_CARD {
                cards.push(e.payload);
            }
        }
        assert_eq!(cards.len(), 1, "the card, not the alert");
        assert_eq!((cards[0]["id"].as_str(), cards[0]["t"].as_str()), (Some(shown.id.as_str()), Some("recovery.requested")));
        assert_eq!(cards[0]["from"], bot.public_key().to_hex());
        rt.shutdown().await;
    }
}
