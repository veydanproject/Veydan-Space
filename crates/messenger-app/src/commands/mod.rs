// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Tauri adapter for the messenger module.
//!
//! This is the only place where a product and the messenger crates meet
//! (internal/messenger-spec.md §4.5). It owns three things and nothing else:
//!
//! 1. `MessengerState`: starts and stops `messenger_runtime::MessengerRuntime`
//!    with a data dir under the app's data dir and the host `SecretStore`;
//!    the module's hooks call it when the app starts and exits and when the
//!    user switches the module on and off.
//! 2. `HostSecretStore`: `SecretStore` backed by the lock's secret box
//!    `messenger`: every value is encrypted with the vault key and kept on
//!    this device only; a closed vault yields `SecretsLocked`.
//! 3. `messenger_*` commands that forward to the runtime and translate
//!    `MessengerError` into `AppError`.
//!
//! Keep this file free of messenger logic; if something needs more than a
//! forwarding call, it belongs in a messenger crate.

pub mod push;
// The phone's gallery in the sheet of the paperclip, and its decoder of HEIC.
pub mod gallery;
// «Поделиться» outside Veydan: a text into another app.
pub mod share_out;
// Notifications of a computer: the app shows them itself while it runs.
#[cfg(desktop)]
pub mod desktop_notify;
// The push handler's entry into the messenger: a JNI export, Android only.
#[cfg(target_os = "android")]
pub mod notify_jni;
// Calls: the commands of the page, forwarded to the runtime.
pub mod calls;
// The post-quantum protection of the account: its state, turning it on,
// the secret made anew, the account from a key backup.
pub mod pq;
// Moderation: requests of strangers, whom I take messages from, groups, invitations.
pub mod moderation;
// A report of a person to the moderators of the project, and its way to the server.
pub mod report;
// A report of a bug to the project, the diagnosis of the network it may carry.
pub mod bug;
/// The calls log of a computer (`calls.log` in the messenger's data folder).
#[cfg(desktop)]
pub mod calls_log;
// Calls on a phone: the call plugin, driven from Rust. Its decisions that
// need no phone are tested on a computer, where the module is otherwise
// absent.
#[cfg(any(mobile, test))]
pub mod call_android;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use messenger_core::{MessengerConfig, MessengerError, SecretStore, TextFormat};
use messenger_core::PubKey;
use messenger_runtime::{
    ChatView, ContactPatch, ContactView, CreatedIdentity, DmAction, GroupKind, GroupOp, GroupView, Identity, InviteView,
    LinkPreview, LinkView, ManifestCheck, ManifestInfo, MessageView, PrivateServerView, ServerPreview,
    MediaKind, MediaServerInput, MediaServerView, MessengerRuntime, Recording, RelationView, TransferView,
    PresenceView, PrivacySettings, ProfileView, RelayView,
    RuntimeStatus, SharedCounts, SharedSection,
};
use messenger_runtime::net::{NetCheck, NetMode, NetStatus};
use serde::Deserialize;
use serde::Serialize;
use std::path::Path;
use crate::media_server::MediaServer;
use messenger_media::common::Common;
#[cfg(desktop)]
use std::sync::OnceLock;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tauri::{Emitter, Manager};
use veydan_core::{AppError, CmdResult};
use veydan_lock::Lock;
use veydan_shell::Shell;
use zeroize::Zeroizing;

/// Emitted with `Vec<RelayView>` whenever relay state changes.
pub const EVENT_RELAY_STATUS: &str = "messenger://relay-status";
/// Emitted with a runtime `UiEvent` (`{name, payload}`): inbound.dm,
/// inbound.meta, ignored, error, notify.
pub const EVENT_RUNTIME: &str = "messenger://event";

/// The id of the module, as the product lists it: the shell keeps its switch
/// (`modules_enabled`, platform-spec 12).
pub(crate) const MODULE_ID: &str = "messenger";

/// The host setting that showed or hid the module until the shell kept the
/// switches; taken away at setup.
pub(crate) const OLD_ENABLED_KEY: &str = "messenger_enabled";

/// What the commands answer while the messenger is switched off.
const STOPPED: &str = "messenger_stopped";

/// Sub-directory of the app data dir owned entirely by the messenger.
pub(crate) const DATA_SUBDIR: &str = "messenger";

/// A task that serves the runtime; aborted when the messenger stops.
type Task = tauri::async_runtime::JoinHandle<()>;

/// The runtime and the tasks that serve it, while the messenger runs.
struct Live {
    rt: Arc<MessengerRuntime>,
    tasks: Vec<Task>,
}

/// Where the runtime lives. Empty while the messenger is switched off and
/// when its start failed: the commands then answer as they did when the start
/// failed, before the messenger could stop — `AppError::Other` with the
/// reason, `messenger_stopped` when it is off.
#[derive(Default)]
struct Slot {
    live: RwLock<Option<Live>>,
    /// Why the last start failed.
    error: RwLock<Option<String>>,
    /// A start and a stop do not overlap.
    switching: tokio::sync::Mutex<()>,
}

impl Slot {
    /// Start the runtime `run` gives and the tasks `serve` spawns for it,
    /// then catch up with what the lock did while it was off. Nothing
    /// happens when it runs already.
    async fn start<F, S>(&self, run: F, serve: S) -> CmdResult<()>
    where
        F: std::future::Future<Output = messenger_core::Result<MessengerRuntime>>,
        S: FnOnce(&Arc<MessengerRuntime>) -> Vec<Task>,
    {
        let _switching = self.switching.lock().await;
        if self.current().is_some() {
            return Ok(());
        }
        match run.await {
            Ok(rt) => {
                let rt = Arc::new(rt);
                let tasks = serve(&rt);
                *write(&self.live) = Some(Live { rt: rt.clone(), tasks });
                *write(&self.error) = None;
                // The store gives keys from here on: the runtime is in its place.
                caught_up(&rt).await;
                Ok(())
            }
            Err(e) => {
                eprintln!("messenger: start failed: {e}");
                *write(&self.error) = Some(e.to_string());
                Err(AppError::Other(e.to_string()))
            }
        }
    }

    /// Abort the tasks, let `before` do what needs the runtime still running,
    /// and shut the runtime down: its relay connections and its database.
    /// Nothing happens when it does not run.
    async fn stop<B, F>(&self, before: B)
    where
        B: FnOnce(Arc<MessengerRuntime>) -> F,
        F: std::future::Future<Output = ()>,
    {
        let _switching = self.switching.lock().await;
        let Some(live) = write(&self.live).take() else { return };
        for task in &live.tasks {
            task.abort();
        }
        before(live.rt.clone()).await;
        live.rt.shutdown().await;
    }

    fn current(&self) -> Option<Arc<MessengerRuntime>> {
        read(&self.live).as_ref().map(|live| live.rt.clone())
    }

    fn runtime(&self) -> CmdResult<Arc<MessengerRuntime>> {
        self.current()
            .ok_or_else(|| AppError::Other(self.error().unwrap_or_else(|| STOPPED.into())))
    }

    fn error(&self) -> Option<String> {
        read(&self.error).clone()
    }

    /// Why there is no runtime, in words for the journal: a start that
    /// failed — the shell then switches it back off, so the switch (`enabled`)
    /// comes after the reason —, switched off by the user, or a start under
    /// way (the app starts the modules after sync). `None` while it runs.
    fn down(&self, enabled: bool) -> Option<String> {
        if self.current().is_some() {
            return None;
        }
        Some(match (self.error(), enabled) {
            (Some(e), _) => format!("the messenger did not start: {e}"),
            (None, false) => "the messenger is switched off".into(),
            (None, true) => "the messenger is starting".into(),
        })
    }
}

/// A lock a panic poisoned still holds what it held.
fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The state of the messenger module. Managed by the module's setup, empty;
/// `start` and `stop` — the module's hooks, which the shell calls when the
/// app starts and exits and when the user switches the module on and off —
/// fill and empty it. A start that fails leaves it empty: the status command
/// reports the error instead of the app refusing to boot.
pub struct MessengerState {
    app: tauri::AppHandle,
    config: MessengerConfig,
    slot: Slot,
    /// The notifications of a computer: made at the first start, kept for
    /// the process, as the system knows the app by them.
    #[cfg(desktop)]
    desktop: OnceLock<Arc<desktop_notify::DesktopNotify>>,
}

/// The configuration of the messenger whose data lie in `data_dir`, as
/// this build has it: with the pinned key of the bot of Veydan Cloud, and
/// with the post-quantum protection that turns on by itself in the loop of
/// a session (internal/pq-plan.md, decision D27: for everyone, no switch;
/// `messenger_runtime::pqkeys::enable`). One for the runtime and for the
/// push handler, which runs without the app (`notify_jni`) and without a
/// session, so both take the bot's messages the same way.
pub(crate) fn config_at(data_dir: impl Into<std::path::PathBuf>) -> MessengerConfig {
    MessengerConfig::new(data_dir).with_bot(crate::cloud_seams::VCLOUD_BOT_PUBKEY).with_pq_auto()
}

impl MessengerState {
    /// Another identity signs on this device now (made, imported, removed):
    /// whoever keeps a course or a copy of the account looks again at once
    /// — a re-creation of the sync vault of the identity before ends
    /// instead of waiting for its hour (internal/cloud-recovery.md 14.3,
    /// fifteenth review, L2-1).
    fn signer_changed(&self) {
        crate::pq_account::poke(&self.app);
    }

    pub fn new(app: tauri::AppHandle, app_data_dir: &Path) -> Self {
        Self {
            app,
            config: config_at(app_data_dir.join(DATA_SUBDIR)),
            slot: Slot::default(),
            #[cfg(desktop)]
            desktop: OnceLock::new(),
        }
    }

    /// Start the runtime and the tasks that serve it: the watchers of the
    /// relays, the manifest, the network and the lock, the push bridge on
    /// Android, the notifications and the unread count on a computer, the
    /// events for the page — and catch up with a reset of the lock made while
    /// it was off. Nothing happens when it runs already. Runs
    /// inside the async runtime. Never panics: a broken messenger must not
    /// take the host down.
    pub async fn start(&self) -> CmdResult<()> {
        let secrets: Arc<dyn SecretStore> = Arc::new(HostSecretStore { app: self.app.clone() });
        // The calls log of a computer, before the engine says anything.
        #[cfg(desktop)]
        calls_log::install(self.config.data_dir());
        #[cfg(desktop)]
        let desktop = self
            .desktop
            .get_or_init(|| desktop_notify::DesktopNotify::start(self.app.clone()))
            .clone();
        let app = self.app.clone();
        // The platform's codecs before the session starts: the uploads it
        // takes up (the end of the last run interrupted them) are videos
        // written anew too (the app's setup keeps them, `gallery::offer_transcoder`).
        let run = MessengerRuntime::start_with_transcoder(self.config.clone(), secrets, platform_transcoder(&self.app));
        self.slot
            .start(run, |rt| {
                serve(
                    &app,
                    rt,
                    #[cfg(desktop)]
                    desktop,
                )
            })
            .await?;
        if let Some(rt) = self.slot.current() {
            self.offer_archive(&rt);
        }
        Ok(())
    }

    /// The archive of the conversation over the runtime's store, for the
    /// handler of its sync entities (`sync`): the archive first, then the
    /// runtime, whose arrival goes on with a restore the last run left.
    fn offer_archive(&self, rt: &Arc<MessengerRuntime>) {
        let arch = self.app.state::<crate::sync::ArchiveSync>();
        let archive = Arc::new(messenger_archive::Archive::new(
            rt.store().clone(),
            Arc::new(messenger_core::traits::SystemClock),
        ));
        arch.provide_store(Some(archive.clone()));
        arch.provide_runtime(Some(Arc::new(crate::sync::LiveRuntime::new(rt.clone(), archive, self.app.clone()))), Some(&self.app));
    }

    /// Stop what `start` started and shut the runtime down: no relay
    /// connection, no watcher, no push registration (a phone: the push server
    /// forgets the device and the push handler loses its keys), no
    /// notification and no count on a computer. Nothing happens when it does
    /// not run.
    pub async fn stop(&self) {
        let app = self.app.clone();
        self.slot
            .stop(|rt| async move {
                // The archive's last word before the runtime goes: on a
                // computer that quits, the open months with news are
                // written; then the handler has no archive and no runtime.
                #[cfg(desktop)]
                if app.state::<veydan_shell::Shell>().exiting() {
                    crate::sync::exit_flush(&app).await;
                }
                let arch = app.state::<crate::sync::ArchiveSync>();
                arch.provide_runtime(None, None);
                arch.provide_store(None);
                #[cfg(mobile)]
                push::stop_bridge(&app, &rt).await;
                // A call under way ends with the runtime: the shell of the phone (service, audio mode, camera) is let go.
                #[cfg(mobile)]
                call_android::stop_bridge(&app).await;
                #[cfg(not(mobile))]
                let _ = (app, rt);
            })
            .await;
        // A phone whose runtime did not run this time (the app started under
        // the screen of an update the network asks for): the push handler
        // still holds the keys of the last run and would open what comes.
        #[cfg(mobile)]
        push::quiet_handler(&self.app).await;
        #[cfg(desktop)]
        {
            if let Some(desktop) = self.desktop.get().cloned() {
                // Waits for the system for up to a second: off the async threads.
                let _ = tauri::async_runtime::spawn_blocking(move || desktop.withdraw()).await;
            }
            // Leaving, the shell redraws nothing more.
            let shell = self.app.state::<veydan_shell::Shell>();
            if !shell.exiting() {
                shell.set_unread(MODULE_ID, 0);
            }
        }
    }

    /// The runtime, or the error the commands answer while there is none.
    pub(crate) fn runtime(&self) -> CmdResult<Arc<MessengerRuntime>> {
        self.slot.runtime()
    }

    /// Why there is no runtime, for the journal of another module that
    /// waits for it ([`Slot::down`]). `None` while it runs.
    pub(crate) fn down(&self) -> Option<String> {
        let enabled = self
            .app
            .try_state::<Shell>()
            .is_none_or(|shell| shell.module_enabled(MODULE_ID));
        self.slot.down(enabled)
    }

    /// The runtime, for a command that shows what the chats hold or speaks
    /// for the user (a message, a read mark, "the page is seen"): refused
    /// with `VaultLocked` while the lock is closed. The session stays up
    /// under the lock, so a call still rings and a notification still comes;
    /// only what the screen of the lock hides is closed
    /// (internal/messenger-spec.md §4.5).
    pub(crate) async fn runtime_unlocked(&self) -> CmdResult<Arc<MessengerRuntime>> {
        let rt = self.runtime()?;
        unlocked(self.app.try_state::<Lock>().as_deref()).await?;
        Ok(rt)
    }

    #[cfg(desktop)]
    pub(crate) fn desktop(&self) -> Option<Arc<desktop_notify::DesktopNotify>> {
        self.desktop.get().cloned()
    }

    /// The chat was read, or the page was seen: its notifications go.
    pub(crate) fn notices_seen(&self, key: Option<&str>) {
        unread_changed();
        #[cfg(desktop)]
        if let Some(d) = self.desktop.get() {
            d.clear(key);
        }
        #[cfg(not(desktop))]
        let _ = key;
    }
}

/// The tasks that serve a runtime that just started, in the order the
/// messenger started them before it could stop.
fn serve(
    app: &tauri::AppHandle,
    rt: &Arc<MessengerRuntime>,
    #[cfg(desktop)] desktop: Arc<desktop_notify::DesktopNotify>,
) -> Vec<Task> {
    // The chunks of a file go with the type the account's retention says,
    // asked as every attempt of an upload starts.
    rt.media().set_chunk_types(Some(Arc::new(PlanChunkTypes(app.clone()))));
    let mut tasks = vec![
        spawn_relay_status_watcher(app.clone(), rt.clone()),
        spawn_manifest_refresher(rt.clone()),
        spawn_required_update(app.clone(), rt.clone()),
    ];
    tasks.extend(spawn_net_watcher(rt.clone()));
    tasks.extend(spawn_lock_watcher(app, rt.clone()));
    // The first state of this runtime is told as a change: the modules
    // that keep a copy of the account (the sync vault, the escrow) look,
    // whatever failed while the messenger was not there (seventh review,
    // S2).
    crate::pq_account::poke(app);
    #[cfg(mobile)]
    tasks.extend(push::spawn_bridge(app.clone(), rt.clone()));
    #[cfg(mobile)]
    tasks.push(call_android::spawn_bridge(app.clone()));
    #[cfg(desktop)]
    tasks.push(desktop_notify::spawn_unread(app.clone(), rt.clone()));
    // An incoming call rings as a toast with its two buttons while the
    // window is not on screen (calls.rs).
    #[cfg(desktop)]
    tasks.push(calls::spawn_desktop_ring(rt.clone(), desktop.clone()));
    // The service notes of the module cloud, to its seam (cloud_notes.rs).
    tasks.push(crate::cloud_notes::spawn_forwarder(app.clone(), rt.clone()));
    // Reports that did not reach the moderators are tried again (report.rs).
    tasks.push(report::spawn_retry(app.clone(), rt.clone()));
    // Reports of a bug that did not reach the project are tried again (bug.rs).
    tasks.push(bug::spawn_retry(app.clone(), rt.clone()));
    tasks.push(spawn_ui_event_forwarder(
        app.clone(),
        rt.clone(),
        #[cfg(desktop)]
        desktop,
    ));
    tasks
}

/// The type of the chunks of a file of a chat (`messenger_media::ChunkTypes`)
/// by how long the account at work keeps its media, as the module `cloud`
/// says through its seam `CloudPlan`: brief below the free days; without
/// the module, without an account or when it cannot say, as bytes. The
/// same days say how long a file of mine goes again as its chunks
/// (`messenger_media::reuse`), as the channels read them.
struct PlanChunkTypes(tauri::AppHandle);

#[async_trait::async_trait]
impl messenger_media::ChunkTypes for PlanChunkTypes {
    async fn chunk_type(&self) -> &'static str {
        chunk_type_of(veydan_shell::seams::media_retention_days(&self.0).await)
    }

    async fn retention_days(&self) -> Option<u64> {
        veydan_shell::seams::media_retention_days(&self.0).await
    }
}

/// `messenger_media::backend::chunk_type` of the seam's days (the free
/// ones without an account, `None` when not known) against the free
/// retention of the app.
fn chunk_type_of(days: Option<u64>) -> &'static str {
    messenger_media::backend::chunk_type(days, veydan_shell::seams::FREE_MEDIA_RETENTION_DAYS)
}

/// What waits in the chats changed: the count on the icon follows.
fn unread_changed() {
    #[cfg(desktop)]
    desktop_notify::unread_changed();
}

/// Polls relay state and emits `EVENT_RELAY_STATUS` when it changes. The
/// UI relies on this instead of polling commands itself.
fn spawn_relay_status_watcher(app: tauri::AppHandle, rt: Arc<MessengerRuntime>) -> Task {
    tauri::async_runtime::spawn(async move {
        let mut last = String::new();
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Ok(list) = rt.relays().list().await else { continue };
            let snapshot = serde_json::to_string(&list).unwrap_or_default();
            if snapshot != last {
                last = snapshot;
                let _ = app.emit(EVENT_RELAY_STATUS, &list);
            }
        }
    })
}

/// Keeps the project's manifest fresh: the runtime asks at most once a day,
/// and only with the Veydan servers chosen; this only wakes it up.
fn spawn_manifest_refresher(rt: Arc<MessengerRuntime>) -> Task {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            if let Err(e) = rt.manifest_refresh(false).await {
                eprintln!("messenger: manifest check: {e}");
            }
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    })
}

/// How often the shell is told again whether the messenger asks the
/// project's network itself (a choice of servers changes it).
const REQUIRED_RECHECK: Duration = Duration::from_secs(60);

/// Gives the shell the manifest in use, from which it reads the update the
/// network asks for (`veydan_shell::required`), and tells it whether the
/// messenger asks the project's network for the next one itself: at the
/// start of the runtime, after every manifest applied and every minute.
/// The signed event as it was fetched, so the shell reads it with its own
/// rules; the built-in manifest as it is. While the runtime does not run
/// (the module off, a start that failed, a runtime stopped: the task is
/// dropped) the shell asks itself.
fn spawn_required_update(app: tauri::AppHandle, rt: Arc<MessengerRuntime>) -> Task {
    tauri::async_runtime::spawn(async move {
        let _shell_asks_after = ShellAsksItself(app.clone());
        let mut adopted = rt.relays().watch_adopted();
        loop {
            adopted.borrow_and_update();
            give_the_shell_the_manifest(&app, rt.relays()).await;
            if let Ok(Err(_)) = tokio::time::timeout(REQUIRED_RECHECK, adopted.changed()).await {
                break;
            }
        }
    })
}

/// When the task of [`spawn_required_update`] ends, the shell asks for the
/// manifest itself again.
struct ShellAsksItself(tauri::AppHandle);

impl Drop for ShellAsksItself {
    fn drop(&mut self) {
        veydan_shell::required::module_asks(&self.0, false);
    }
}

/// Whether the messenger asks the project's network for the manifest: only
/// with the Veydan servers chosen (`MessengerRuntime::manifest_refresh`).
fn messenger_asks_for_the_manifest(mode: Option<messenger_runtime::ServersMode>) -> bool {
    mode == Some(messenger_runtime::ServersMode::Veydan)
}

async fn give_the_shell_the_manifest<R: tauri::Runtime>(app: &tauri::AppHandle<R>, relays: &messenger_runtime::RelayService) {
    let asks = relays.servers_mode().await.map(messenger_asks_for_the_manifest).unwrap_or(false);
    veydan_shell::required::module_asks(app, asks);
    offer_manifest_in_use(app, relays).await;
}

/// The manifest `relays` keeps in use, to the shell.
async fn offer_manifest_in_use<R: tauri::Runtime>(app: &tauri::AppHandle<R>, relays: &messenger_runtime::RelayService) {
    match relays.manifest_in_use_signed().await {
        Ok(Some(event)) => veydan_shell::required::offer_signed(app, &event).await,
        Ok(None) => veydan_shell::required::offer_built_in(app, messenger_runtime::EMBEDDED_MANIFEST_JSON).await,
        Err(e) => eprintln!("messenger: the manifest in use is not given to the shell: {e}"),
    }
}

/// Keeps an eye on the way to the project's servers: relays that stay down
/// and uploads that fail are signs that the direct way is restricted, and
/// the runtime then finds out whether a bridge would help. What is to be
/// done about it is the runtime's to decide; this only wakes it up. A beat
/// every two seconds lets the runtime notice that the device slept: by how
/// long the sleep between two beats took by the wall clock
/// (`net_beating`), not by the time between them, which holds the beat's
/// own as well.
fn spawn_net_watcher(rt: Arc<MessengerRuntime>) -> [Task; 3] {
    const BEAT: Duration = Duration::from_secs(2);
    let beating = rt.clone();
    let beat = tauri::async_runtime::spawn(async move { beating.net_beating(BEAT).await });
    let watched = rt.clone();
    let watch = tauri::async_runtime::spawn(async move {
        let mut ticks: u32 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            if let Err(e) = watched.net_watch().await {
                eprintln!("messenger net: watch: {e}");
            }
            // Once an hour: a list of bridges that grew old, a hold that ran out.
            ticks = ticks.wrapping_add(1);
            if ticks.is_multiple_of(360) {
                if let Err(e) = watched.net_tick().await {
                    eprintln!("messenger net: tick: {e}");
                }
            }
        }
    });
    let hear = tauri::async_runtime::spawn(async move {
        let mut rx = rt.ui_events();
        loop {
            match rx.recv().await {
                Ok(event) => rt.net_heard(&event).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    [beat, watch, hear]
}

/// Forwards runtime UI events to the webview as `EVENT_RUNTIME`. On a
/// computer a `notify` goes by the notifications first: when the system
/// shows it, the event says so (`os: true`) and the page shows no card.
/// A `notify` of a chat another device of mine is reading now goes to
/// neither (ROO-1275): the event says so (`elsewhere: true`) and is only
/// counted; the message is in the chat.
fn spawn_ui_event_forwarder(
    app: tauri::AppHandle,
    rt: Arc<MessengerRuntime>,
    #[cfg(desktop)] desktop: Arc<desktop_notify::DesktopNotify>,
) -> Task {
    tauri::async_runtime::spawn(async move {
        let mut rx = rt.ui_events();
        loop {
            match rx.recv().await {
                #[allow(unused_mut)]
                Ok(mut ev) => {
                    if ev.name == "notify" && read_elsewhere(&rt, &ev.payload).await {
                        eprintln!("messenger notify: not shown, read elsewhere");
                        ev.payload["elsewhere"] = serde_json::Value::Bool(true);
                    } else {
                        #[cfg(desktop)]
                        if ev.name == "notify" && desktop.take(&rt, &ev.payload).await {
                            ev.payload["os"] = serde_json::Value::Bool(true);
                        }
                    }
                    // Read on another device of mine: its notifications go here too.
                    if ev.name == messenger_runtime::UI_EVENT_CHAT_READ {
                        unread_changed();
                        #[cfg(desktop)]
                        desktop.clear(ev.payload["chat_id"].as_str());
                        #[cfg(mobile)]
                        push::read_elsewhere(&app, ev.payload["chat_id"].as_str());
                    }
                    let _ = app.emit(EVENT_RUNTIME, &ev);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    })
}

/// Whether the chat of a `notify` is being read on another device of mine
/// now. A notice of no chat, or a store that does not answer: not.
async fn read_elsewhere(rt: &MessengerRuntime, payload: &serde_json::Value) -> bool {
    match payload["chat_id"].as_str() {
        Some(chat) => rt.read_elsewhere(chat).await.unwrap_or(false),
        None => false,
    }
}

/// The box of the lock the messenger keeps its secrets in.
pub(crate) const SECRET_BOX: &str = "messenger";

/// `SecretStore` of the messenger: the lock's box `messenger`. Reaches the
/// lock through the app on each call.
struct HostSecretStore {
    app: tauri::AppHandle,
}

impl HostSecretStore {
    /// Until the runtime is in its place the store answers "locked": early
    /// calls (the signer probe in `MessengerRuntime::start`) get no key, and
    /// `refresh_signer` picks it up on the first status call. A runtime that
    /// is stopping gets none either.
    fn lock(&self) -> messenger_core::Result<tauri::State<'_, Lock>> {
        let running = self
            .app
            .try_state::<MessengerState>()
            .is_some_and(|messenger| messenger.slot.current().is_some());
        if !running {
            return Err(MessengerError::SecretsLocked);
        }
        Ok(self.app.state())
    }
}

/// The box of the lock in the words of `SecretStore`, for the app's store
/// and the doubles of its tests alike: what an error says of the value is
/// the lock's word ([`veydan_lock::SecretBox::read`], `BoxFailure::of`). `Crypto` is a
/// value there that no key of this device opens, so the messenger may
/// write over it (`IdentityService::pq_stored`); a value under a replaced
/// key of the vault that is still closed, like any failure of the store,
/// is `Storage`, which says nothing of what it holds; a closed vault is
/// `SecretsLocked`.
pub(crate) mod lock_box {
    use messenger_core::{MessengerError, Result};
    use veydan_lock::{BoxFailure, SecretBox};
    use zeroize::Zeroizing;

    pub(crate) fn error(f: BoxFailure) -> MessengerError {
        match f {
            BoxFailure::Locked => MessengerError::SecretsLocked,
            BoxFailure::Undecryptable => MessengerError::Crypto(veydan_lock::Error::DecryptFailed.to_string()),
            BoxFailure::Store(m) => MessengerError::Storage(m),
        }
    }

    pub(crate) async fn get(b: SecretBox<'_>, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        b.read(key).await.map_err(error)
    }

    pub(crate) async fn put(b: SecretBox<'_>, key: &str, value: &[u8]) -> Result<()> {
        b.put(key, value).await.map_err(|e| error(BoxFailure::of(e)))
    }

    pub(crate) async fn delete(b: SecretBox<'_>, key: &str) -> Result<()> {
        b.delete(key).await.map_err(|e| error(BoxFailure::of(e)))
    }
}

#[async_trait]
impl SecretStore for HostSecretStore {
    async fn get(&self, key: &str) -> messenger_core::Result<Option<Zeroizing<Vec<u8>>>> {
        lock_box::get(self.lock()?.secret_box(SECRET_BOX), key).await
    }

    async fn put(&self, key: &str, value: &[u8]) -> messenger_core::Result<()> {
        lock_box::put(self.lock()?.secret_box(SECRET_BOX), key, value).await
    }

    async fn delete(&self, key: &str) -> messenger_core::Result<()> {
        lock_box::delete(self.lock()?.secret_box(SECRET_BOX), key).await
    }

    async fn is_unlocked(&self) -> bool {
        match self.lock() {
            Ok(lock) => lock.secret_box(SECRET_BOX).is_unlocked(),
            Err(_) => false,
        }
    }
}

/// Every event of the lock may change whether the push handler is to hold
/// keys: they follow at once. Giving up what no key at hand reads
/// (`Lock::give_up_unread`) may take the key the messenger kept, and the
/// demo data wipes every box: the identity goes with its key, and the
/// messenger stands without a key until one is imported. A reset of the
/// vault empties no box — it carries the key to its new key, or is refused
/// while the key is unread (`Error::SecretsUnread`) — so the identity
/// stays through it. The box may still be closed when the loss is told
/// (demo data wipes the key row and sets a lock after), so each event that
/// may have opened it looks again, and so do events lost on the way.
fn spawn_lock_watcher(app: &tauri::AppHandle, rt: Arc<MessengerRuntime>) -> Option<Task> {
    let lock = app.try_state::<Lock>()?;
    let mut events = lock.subscribe();
    Some(tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    push::lock_changed();
                    if event == veydan_lock::Event::Locked {
                        // Behind the lock the page is not seen: no heartbeat
                        // of presence until it says so again.
                        let _ = rt.presence_foreground(false).await;
                    } else {
                        forget_lost_identity(&rt).await;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    push::lock_changed();
                    forget_lost_identity(&rt).await;
                }
                Err(_) => break,
            }
        }
    }))
}

/// What the lock did while the messenger was off reached no watcher: a
/// give-up or the demo data then took the key all the same. A runtime that has just started looks
/// once, as the watcher looks at each event; a box that is closed now is
/// looked into by the watcher when it opens.
async fn caught_up(rt: &MessengerRuntime) {
    push::lock_changed();
    forget_lost_identity(rt).await;
}

/// The identity goes when its key is no longer in the open box: giving up
/// what nothing reads, or the demo data, took it (a reset of the vault
/// carries the key to its new key or is refused, and keeps it). A closed box or a key that does not decrypt keeps
/// it, and so does a secret beside the key that cannot be read now
/// (`drop_identity`). The key is asked for again when the removal has its
/// turn (`IdentityService::delete_lost`): an import that wrote it back
/// meanwhile keeps its identity.
async fn forget_lost_identity(rt: &MessengerRuntime) {
    if !matches!(rt.identity().load_keys().await, Err(MessengerError::SecretMissing(_))) {
        return;
    }
    if let Err(e) = remove_identity(rt, true).await {
        eprintln!("messenger: the identity whose key is gone stays: {e}");
    }
}

/// Whether a secret the removal of the identity deletes is kept on this
/// device and cannot be read now: the key of the account, its post-quantum
/// secret or the earlier ones. The store says so with `SecretsLocked` (the
/// vault is closed, or its key is another lock's) and with `Storage` (the
/// value may be under a replaced key of the vault that waits for the PIN
/// this device had: `lock_box`). A value that is not there, or that no key
/// of this device will open (`Crypto`), is not one: nothing is lost with it.
async fn secrets_unread(rt: &MessengerRuntime) -> bool {
    let unread = |e: &MessengerError| {
        matches!(
            e,
            MessengerError::SecretsLocked | MessengerError::Storage(_)
        )
    };
    let identity = rt.identity();
    identity.load_keys().await.is_err_and(|e| unread(&e))
        || identity.pq_stored().await.is_err_and(|e| unread(&e))
        || identity.pq_earlier().await.is_err_and(|e| unread(&e))
}

/// Remove the identity: the push registration, the key, the row, the session.
/// Its chats, contacts and groups stay with the record of whose they are
/// (`messenger_store::account`): the same key imported again finds them,
/// another key made or imported wipes them first (`IdentityService::persist`).
///
/// Refused with `secrets_unread`, nothing touched — the registration of
/// push neither — while a secret of the identity cannot be read now
/// ([`secrets_unread`]): the removal deletes the values of the box without
/// a key, so on a device whose vault waits for an earlier PIN, or whose
/// lock does not open its key, it would delete the only copy of the key of
/// the account and of its post-quantum secret, unread (pq-plan §11, row
/// 131). Leaving them in the box instead would break the rule the removal
/// stands on — no secret of an account outlives its identity on the
/// device: the next key imported would find them as its own. The ways on:
/// the one that reads them — the PIN this device had or its recovery key
/// (`vault_replaced_keys_open`, the recovery of the lock); the person's
/// own backup of the key imported over the identity, which writes the key
/// again and removes nothing ([`messenger_identity_import`]); and the word
/// of the person that what waits is given up
/// (`vault_replaced_keys_give_up`), after which nothing is unread.
async fn drop_identity(rt: &MessengerRuntime) -> CmdResult<()> {
    remove_identity(rt, false).await
}

/// [`drop_identity`]; with `lost`, of an identity whose key is gone from
/// the box (the watcher of the lock), and only while it still is when the
/// removal has its turn: one at a time with an import
/// (`IdentityService::delete_lost`).
async fn remove_identity(rt: &MessengerRuntime, lost: bool) -> CmdResult<()> {
    if secrets_unread(rt).await {
        return Err(AppError::SecretsUnread);
    }
    // The push server is told to forget the device while there is still a
    // key to sign the request with. It is not a reason to keep the identity:
    // a registration nobody renews runs out by itself.
    if let Err(e) = rt.push_unregister().await {
        eprintln!("messenger push: the registration was not taken back: {e}");
    }
    if lost {
        if !rt.identity().delete_lost().await.map_err(map_err)? {
            // The key is back (an import): the identity is not a lost one.
            return Ok(());
        }
    } else {
        rt.identity().delete().await.map_err(map_err)?;
    }
    rt.refresh_signer().await.map_err(map_err)?;
    // The push handler's copy of the keys goes with the identity.
    push::lock_changed();
    Ok(())
}

/// `VaultLocked` while the lock is closed; an app without a lock closes nothing.
async fn unlocked(lock: Option<&Lock>) -> CmdResult<()> {
    match lock {
        Some(lock) if lock.is_locked().await => Err(AppError::VaultLocked),
        _ => Ok(()),
    }
}

fn map_err(e: MessengerError) -> AppError {
    // An error of the identity the screens word themselves goes as its
    // stable code (`identity_other_account`), as the refusals below do.
    if let Some(code) = messenger_runtime::identity_error_code(&e) {
        return AppError::Other(code.into());
    }
    match e {
        MessengerError::SecretsLocked => AppError::VaultLocked,
        MessengerError::Storage(m) => AppError::Db(m),
        MessengerError::Io(m) => AppError::Io(m),
        MessengerError::NotLoggedIn => AppError::NotFound("messenger identity".into()),
        // Validation messages reach the UI as they are: relationship
        // refusals are stable codes (`dm_waiting_approval`, …) it translates.
        MessengerError::Invalid(m) => AppError::Other(m),
        other => AppError::Other(other.to_string()),
    }
}

// ─── Status / enable ────────────────────────────────────────────────────────

/// What the UI needs to decide whether to show the module.
#[derive(Serialize)]
pub struct MessengerStatus {
    /// Always `true` when this command exists; the UI treats a missing
    /// command as `compiled: false`.
    pub compiled: bool,
    /// The module is switched on: the shell's switch (`modules_enabled`).
    pub enabled: bool,
    pub runtime: Option<RuntimeStatus>,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn messenger_status(
    shell: tauri::State<'_, Shell>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessengerStatus> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let enabled = shell.module_enabled(MODULE_ID);
        let runtime = match messenger.slot.current() {
            Some(rt) => {
                // The vault may have been unlocked since start-up; pick up the signer.
                if let Err(e) = rt.refresh_signer().await {
                    eprintln!("messenger: refresh_signer: {e}");
                }
                Some(rt.status().await.map_err(map_err)?)
            }
            None => None,
        };
        Ok(MessengerStatus { compiled: true, enabled, runtime, error: messenger.slot.error() })
    })
    .await
}

/// The module's switch, as the Modules section of the settings turns it: on
/// starts the runtime (and stays off when it does not start), off stops it.
/// Off is refused while the messenger is the only module that is on.
#[tauri::command]
pub async fn messenger_set_enabled(enabled: bool, shell: tauri::State<'_, Shell>) -> CmdResult<()> {
    shell.set_module_enabled(MODULE_ID, enabled).await
}

// ─── Identity ───────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_identity_get(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Option<Identity>> {
    messenger.runtime()?.identity().get().await.map_err(map_err)
}

/// The fewest characters of the password of a backup (`ncryptsec`): the
/// forms ask as many, and so does a direct call.
const MIN_BACKUP_PASSWORD: usize = 8;

fn backup_password(password: &str) -> CmdResult<()> {
    if password.chars().count() < MIN_BACKUP_PASSWORD {
        return Err(AppError::Other(format!("the backup password is shorter than {MIN_BACKUP_PASSWORD} characters")));
    }
    Ok(())
}

#[tauri::command]
pub async fn messenger_identity_create(
    password: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<CreatedIdentity> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        backup_password(&password)?;
        let rt = messenger.runtime()?;
        // Protected from its first moment (F1 of the QA of 2026-12-10,
        // pq-plan D38): the backup shown at the first start is the key
        // backup v2 that carries the secret.
        let created = rt.identity_create(&password).await.map_err(map_err)?;
        if rt.refresh_signer().await.map_err(map_err)? {
            messenger.signer_changed();
        }
        // A sync bound to the vault of another account switches at once
        // (platform-spec 9.9).
        veydan_sync_host::switch::identity_changed(&messenger.app);
        Ok(created)
    })
    .await
}

/// `kind` is `nsec` (also accepts hex), `ncryptsec` (needs `password`; the
/// key backup of either kind, `ncryptsec1…` or `vbackup1…`, whose
/// post-quantum secret is taken when the record of the account agrees:
/// `messenger_identity_import_backup` tells what became of it) or
/// `mnemonic` (`password` is the optional BIP-39 passphrase).
///
/// With an identity on the device the import is refused, with one
/// exception that loses nothing: the key of that very identity, of any
/// kind, while the stored one does not read — the vault keeps it under a
/// replaced key that waits for a PIN nobody has, or it was given up
/// (`vault_replaced_keys_give_up`). Then the key is written again under
/// the key the vault has open, and the account goes on with its chats
/// (`IdentityService::take`; pq-plan §11, row 131).
#[tauri::command]
pub async fn messenger_identity_import(
    kind: String,
    secret: String,
    password: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Identity> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        let (identity, signer) =
            import_identity(&rt, &kind, &secret, &password.unwrap_or_default()).await?;
        if signer {
            messenger.signer_changed();
        }
        // A sync bound to the vault of another account switches at once
        // (platform-spec 9.9).
        veydan_sync_host::switch::identity_changed(&messenger.app);
        Ok(identity)
    })
    .await
}

/// The import of [`messenger_identity_import`] on the runtime: the
/// identity, and whether the session took another signer.
async fn import_identity(
    rt: &MessengerRuntime,
    kind: &str,
    secret: &str,
    pw: &str,
) -> CmdResult<(Identity, bool)> {
    let svc = rt.identity();
    let res = match kind {
        "nsec" => svc.import_nsec(secret).await,
        "ncryptsec" => rt
            .identity_import_backup(secret, pw)
            .await
            .map(|imported| imported.identity),
        "mnemonic" => svc.import_mnemonic(secret, pw).await,
        other => Err(MessengerError::Invalid(format!(
            "unknown import kind: {other}"
        ))),
    };
    let identity = res.map_err(map_err)?;
    Ok((identity, rt.refresh_signer().await.map_err(map_err)?))
}

/// The key backup under `password`: `{line, generation, mark}` — one
/// string of either kind, `vbackup1…` with the post-quantum secret when
/// this device is its rightful holder, else the `ncryptsec1…` an account
/// always got (`pq_backup_export`), and what names the secret it carries
/// (`generation` 0 and `mark` null without one). Making it notes no copy:
/// the person says it is kept with `messenger_pq_backup_kept`, given the
/// same `generation` and `mark`.
#[tauri::command]
pub async fn messenger_identity_export(
    password: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::pqaccount::PqBackupMade> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        backup_password(&password)?;
        messenger.runtime()?.pq_backup_export(&password).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_identity_delete(
    force: Option<bool>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime()?;
        // What was changed here reaches the vault of the account while its
        // key is still here; a sync that cannot finish is told
        // (`sync_account_unsynced`) and the person chooses: wait, or remove
        // with `force` (platform-spec 9.9).
        if !force.unwrap_or(false) {
            veydan_sync_host::switch::final_sync(&messenger.app).await?;
        }
        let leaving = rt.identity().get().await.ok().flatten().map(|id| id.pubkey.as_hex().to_string());
        drop_identity(&rt).await?;
        // The device remembers whose key left it: another key that comes
        // takes the data of this account from the device, whatever the
        // storage answers; this key coming back finds it (platform-spec 9.9).
        if let Some(account) = leaving {
            veydan_sync_host::switch::key_left(&messenger.app, &account).await;
        }
        messenger.signer_changed();
        Ok(())
    })
    .await
}

// ─── Relays / manifest ──────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_relays_list(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<RelayView>> {
    messenger.runtime()?.relays().list().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_relays_add(
    url: String,
    api_key: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<RelayView> {
    messenger.runtime()?.relays().add_user(&url, api_key).await.map_err(map_err)
}

// ─── Profiles / contacts ────────────────────────────────────────────────────

fn parse_pubkey(hex: &str) -> CmdResult<PubKey> {
    PubKey::parse(hex).ok_or_else(|| AppError::Other("expected a 64-hex public key".into()))
}

#[derive(Deserialize)]
pub struct ContactPatchInput {
    /// `null` clears; missing leaves untouched.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub nickname: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub note: Option<Option<String>>,
}

fn deserialize_double_option<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(d)?))
}

#[tauri::command]
pub async fn messenger_profile_get(
    pubkey: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<ProfileView>> {
    messenger.runtime()?.profiles().get(&parse_pubkey(&pubkey)?).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_profile_request(pubkey: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.request_profile(&parse_pubkey(&pubkey)?).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_profile_own_get(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Option<ProfileView>> {
    messenger.runtime()?.my_profile().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_profile_own_set(
    input: messenger_contacts_input::ProfileInput,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ProfileView> {
    messenger.runtime()?.publish_own_profile(&input).await.map_err(map_err)
}

/// Re-export so the command signature can name the type without the adapter
/// depending on the contacts crate directly.
pub mod messenger_contacts_input {
    pub use messenger_runtime::ProfileInput;
}

/// The links to profiles elsewhere a user can add, in the order of the picker.
#[tauri::command]
pub async fn messenger_social_platforms(
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<messenger_runtime::SocialPlatform>> {
    Ok(messenger.runtime()?.social_platforms())
}

/// A bio as it will show: the live preview of the editor.
#[tauri::command]
pub async fn messenger_bio_parse(
    markup: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<messenger_runtime::Span>> {
    Ok(messenger.runtime()?.bio_parse(&markup))
}

/// A picked picture, decoded and held for the crop. Like a picked file, it
/// is read only when the user picked it: an Android `content://` source,
/// or a path the computer's picker has let in.
#[tauri::command]
pub async fn messenger_avatar_prepare(
    source: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::AvatarPreview> {
    use tauri_plugin_fs::FsExt;
    // iOS names the picked file by a `file://` URL (`veydan_shell::picked_path`).
    let source = veydan_shell::picked_path(&source).into_owned();
    let rt = messenger.runtime()?;
    let path = std::path::PathBuf::from(&source);
    // A `content://` of Android, or a file the picker did not let into the
    // scope of fs — the gallery of the phone hands its copy over in the
    // app's cache (iOS): the shell reads it from there, or refuses it.
    if source.starts_with("content://") || !app.try_fs_scope().is_some_and(|s| s.is_allowed(&path)) {
        let picked = app.state::<veydan_shell::Shell>().open_source(&source)?;
        let bytes = read_picked(picked, messenger_runtime::avatars::MAX_PICK_BYTES).await?;
        return rt.avatar_prepare_bytes(bytes).await.map_err(map_err);
    }
    rt.avatar_prepare(&path).await.map_err(map_err)
}

/// The bytes of a picked source, at most `max` of them; a larger file is
/// refused as an avatar too large.
async fn read_picked(source: veydan_shell::FileSource, max: usize) -> CmdResult<Vec<u8>> {
    if source.len.is_some_and(|n| n > max as u64) {
        return Err(AppError::Other("avatar_too_large".into()));
    }
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<Vec<u8>> {
        use std::io::Read;
        let file = (source.open)().map_err(AppError::io)?;
        let mut out = Vec::new();
        file.take(max as u64 + 1).read_to_end(&mut out).map_err(AppError::io)?;
        if out.len() > max {
            return Err(AppError::Other("avatar_too_large".into()));
        }
        Ok(out)
    })
    .await
    .map_err(AppError::io)?
}

/// Make the part `rect` of the prepared picture my avatar; my profile as
/// it is now.
#[tauri::command]
pub async fn messenger_avatar_set(
    token: String,
    rect: messenger_runtime::CropRect,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ProfileView> {
    messenger.runtime()?.avatar_set(&token, rect).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_avatar_remove(messenger: tauri::State<'_, MessengerState>) -> CmdResult<ProfileView> {
    messenger.runtime()?.avatar_remove().await.map_err(map_err)
}

/// The avatar at `url` as a `data:` url, or `null` while it is fetched;
/// `avatar.ready {url}` follows as a runtime event.
#[tauri::command]
pub async fn messenger_avatar_cached(url: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<Option<String>> {
    messenger.runtime()?.avatar_cached(&url).await.map_err(map_err)
}

/// My phone, which never goes into kind 0, and whether my card carries it.
#[tauri::command]
pub async fn messenger_own_private_get(
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::OwnPrivateView> {
    messenger.runtime()?.own_private_get().await.map_err(map_err)
}

/// `phone` in any way of writing a number; `null` or empty removes it.
/// Error: `phone_invalid`.
#[tauri::command]
pub async fn messenger_own_private_set(
    phone: Option<String>,
    share_phone: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::OwnPrivateView> {
    messenger.runtime()?.own_private_set(phone.as_deref(), share_phone).await.map_err(map_err)
}

/// How wide I made the panes of the app: key → px, the same on every
/// computer of mine; `ui_prefs.updated {w}` follows a change from another.
#[tauri::command]
pub async fn messenger_ui_prefs_get(
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<std::collections::BTreeMap<String, u32>> {
    messenger.runtime()?.ui_prefs_get().await.map_err(map_err)
}

/// Keep `px` as the width of the pane `key` (`[a-z0-9._-]`, 1–40; 200…2000);
/// `null` forgets it. My other devices hear of it within a few seconds.
/// Returns the whole map. Error: `ui_pref_invalid`.
#[tauri::command]
pub async fn messenger_ui_prefs_set(
    key: String,
    px: Option<u32>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<std::collections::BTreeMap<String, u32>> {
    messenger.runtime()?.ui_prefs_set(&key, px).await.map_err(map_err)
}

/// The unsent text of each conversation, as this device keeps it: the
/// newest first. Never sent anywhere.
#[tauri::command]
pub async fn messenger_drafts_get(
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<messenger_runtime::DraftView>> {
    messenger.runtime()?.drafts_get().await.map_err(map_err)
}

/// Keep `text` as the draft of `chat` (`md`: written in Markdown); an
/// empty text forgets it. Error: `draft_invalid`.
#[tauri::command]
pub async fn messenger_draft_set(
    chat: String,
    text: String,
    md: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.draft_set(&chat, &text, md).await.map_err(map_err)
}

/// The phone a contact sent me in its own card.
#[tauri::command]
pub async fn messenger_contact_private_get(
    pubkey: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::ContactPrivateView> {
    messenger.runtime()?.contact_private_get(&pubkey).await.map_err(map_err)
}

/// Send a contact card to `chat` (a person or `group:<id>`): mine when
/// `pubkey` is `null`, with my phone when `include_phone`; another
/// person's never carries a phone. `server` (a private server of mine)
/// puts its card on my card, and approves the person in the private chat
/// there.
#[tauri::command]
pub async fn messenger_card_send(
    chat: String,
    pubkey: Option<String>,
    include_phone: bool,
    server: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger
            .runtime_unlocked()
            .await?
            .card_send_with_server(&chat, pubkey.as_deref(), include_phone, server.as_deref())
            .await
            .map_err(map_err)
    })
    .await
}

/// "Add contact" on a received card. Errors: `card_unknown`, `card_is_me`.
#[tauri::command]
pub async fn messenger_card_accept(
    message_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.card_accept(&message_id).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_nip05_verify(pubkey: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<bool> {
    messenger.runtime()?.verify_nip05(&parse_pubkey(&pubkey)?).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_contacts_list(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<ContactView>> {
    messenger.runtime()?.contacts().list().await.map_err(map_err)
}

/// `key` is an npub, a hex key or a NIP-05 identifier.
#[tauri::command]
pub async fn messenger_contacts_add(
    key: String,
    nickname: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ContactView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.contact_add(&key, nickname.as_deref()).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_contacts_update(
    pubkey: String,
    patch: ContactPatchInput,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ContactView> {
    let p = ContactPatch { nickname: patch.nickname, note: patch.note };
    messenger.runtime()?.contact_update(&parse_pubkey(&pubkey)?, &p).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_contacts_remove(pubkey: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.contact_remove(&parse_pubkey(&pubkey)?).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_contacts_set_followed(
    pubkey: String,
    followed: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.contact_set_followed(&parse_pubkey(&pubkey)?, followed).await.map_err(map_err)
}

// ─── Chats / DM ─────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_chats_list(
    include_archived: Option<bool>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<ChatView>> {
    messenger.runtime_unlocked().await?.chats(include_archived.unwrap_or(false)).await.map_err(map_err)
}

/// Open (creating if needed) the chat with `peer` (npub or hex).
#[tauri::command]
pub async fn messenger_chat_open(peer: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<ChatView> {
    messenger.runtime_unlocked().await?.chat_open(&peer).await.map_err(map_err)
}

/// One page of visible messages, oldest first, strictly older than `before`.
/// The newest page is the chat opening: the archive restores its months
/// before the others.
#[tauri::command]
pub async fn messenger_chat_messages(
    chat_id: String,
    before: Option<i64>,
    limit: Option<i64>,
    messenger: tauri::State<'_, MessengerState>,
    archive: tauri::State<'_, crate::sync::ArchiveSync>,
) -> CmdResult<Vec<MessageView>> {
    if before.is_none() {
        archive.set_open(crate::sync::scope_of_chat(&chat_id));
    }
    messenger.runtime_unlocked().await?.messages(&chat_id, before, limit.unwrap_or(50)).await.map_err(map_err)
}

/// The messages of a chat that hold every word of `query`, each as the
/// start of a word, in any case, with or without marks: a page, the newest
/// first, past `before` (the `next_before` of the page before); `total` counts them all, `partial`
/// while the index is still being written. A query of blanks finds
/// nothing; error `search_invalid` past 256 bytes. Read on this device
/// alone.
#[tauri::command]
pub async fn messenger_search_messages(
    chat_id: String,
    query: String,
    before: Option<messenger_runtime::SearchCursor>,
    limit: Option<u32>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::SearchPage> {
    messenger.runtime_unlocked().await?.search_messages(&chat_id, &query, before, limit).await.map_err(map_err)
}

/// The chats whose messages hold every word of `query`, the one with the
/// newest match first: how many match and the newest of them. As
/// `messenger_search_messages` for the query and its errors.
#[tauri::command]
pub async fn messenger_search_chats(
    query: String,
    limit: Option<u32>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::ChatSearchResult> {
    messenger.runtime_unlocked().await?.search_chats(&query, limit).await.map_err(map_err)
}

/// How many messages each section of what a chat has shared holds.
#[tauri::command]
pub async fn messenger_chat_shared_counts(
    chat_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<SharedCounts> {
    messenger.runtime_unlocked().await?.shared_counts(&chat_id).await.map_err(map_err)
}

/// One page of a section of what a chat has shared, newest first, strictly older than `before`.
#[tauri::command]
pub async fn messenger_chat_shared(
    chat_id: String,
    section: SharedSection,
    before: Option<i64>,
    limit: Option<i64>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<MessageView>> {
    messenger.runtime_unlocked().await?.shared(&chat_id, section, before, limit.unwrap_or(60)).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_privacy_get(messenger: tauri::State<'_, MessengerState>) -> CmdResult<PrivacySettings> {
    messenger.runtime()?.privacy_settings().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_privacy_set(
    read_receipts: bool,
    presence: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<PrivacySettings> {
    messenger.runtime()?.privacy_set(PrivacySettings { read_receipts, presence }).await.map_err(map_err)
}

/// When each approved contact was last seen; empty with presence off.
#[tauri::command]
pub async fn messenger_presence_list(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<PresenceView>> {
    messenger.runtime()?.presence_list().await.map_err(map_err)
}

/// The page is in sight (said again every 45 s while it is) or hidden.
/// In sight is refused while the lock is closed: nothing is seen then.
#[tauri::command]
pub async fn messenger_presence_foreground(
    visible: bool,
    messenger: tauri::State<'_, MessengerState>,
    app: tauri::AppHandle,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box
    // (`command_futures`; back on the screen the transfers stopped away are
    // taken up again, a large future).
    Box::pin(async move {
        let rt = if visible { messenger.runtime_unlocked().await? } else { messenger.runtime()? };
        if !visible {
            // Out of sight: the open months of the archive with news are written.
            crate::sync::background(&app);
        }
        rt.presence_foreground(visible).await.map_err(map_err)
    })
    .await
}

/// The page reads this chat now (said again while the user does something
/// in it), or none: the window lost the focus, the chat closed, the page
/// is hidden. My other devices then show nothing for it. A chat is refused
/// while the lock is closed, and taken for none while the screen of the
/// system is locked (`desktop_notify::session_locked`: Linux so far).
/// Each word is numbered as it comes, before those checks: a chat that
/// waited for them while a later word went through is dropped.
#[tauri::command]
pub async fn messenger_focus(chat_id: Option<String>, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let rt = if chat_id.is_some() { messenger.runtime_unlocked().await? } else { messenger.runtime()? };
    // The push handler of this phone shows nothing of the chat on the screen.
    #[cfg(mobile)]
    push::open_chat(chat_id.clone(), asked);
    #[cfg(desktop)]
    let chat_id = match chat_id {
        Some(_) if ::desktop_notify::session_locked().await => None,
        other => other,
    };
    rt.focus(chat_id, asked).await.map_err(map_err)
}

/// Not while the lock is closed: the chat is not on the screen then.
#[tauri::command]
pub async fn messenger_chat_mark_read(chat_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime_unlocked().await?.chat_mark_read(&chat_id).await.map_err(map_err)?;
    messenger.notices_seen(Some(&chat_id));
    Ok(())
}

#[tauri::command]
pub async fn messenger_chat_set_pinned(
    chat_id: String,
    pinned: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.dm().set_pinned(&chat_id, pinned).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_chat_set_archived(
    chat_id: String,
    archived: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.dm().set_archived(&chat_id, archived).await.map_err(map_err)?;
    unread_changed();
    Ok(())
}

/// Direct chats and groups alike: a muted chat tells nothing (no sound, no
/// notification) and stays out of the total; my other devices follow.
#[tauri::command]
pub async fn messenger_chat_set_muted(
    chat_id: String,
    muted: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.dm().set_muted(&chat_id, muted).await.map_err(map_err)?;
    unread_changed();
    Ok(())
}

/// Removes the chat and its messages from this device only. A group goes
/// from the archive too; a personal chat's deletion is an event the
/// archive keeps as any other.
#[tauri::command]
pub async fn messenger_chat_delete(
    chat_id: String,
    messenger: tauri::State<'_, MessengerState>,
    app: tauri::AppHandle,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.chat_delete(&chat_id).await.map_err(map_err)?;
        if let Some(group) = chat_id.strip_prefix("group:") {
            crate::sync::group_forgotten(&app, group).await;
        }
        unread_changed();
        Ok(())
    })
    .await
}

/// Send a text DM to an npub/hex key; returns the stored message. `fmt`:
/// `md` when the text is written in Markdown; left out, plain text.
#[tauri::command]
pub async fn messenger_dm_send_text(
    to: String,
    text: String,
    reply_to: Option<String>,
    fmt: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let format = TextFormat::from_name(fmt.as_deref());
        messenger.runtime_unlocked().await?.dm_send_text_as(&to, &text, format, reply_to.as_deref()).await.map_err(map_err)
    })
    .await
}

/// Forward messages of `source_chat` to `targets` (chat ids, at most
/// `MAX_FORWARD_TARGETS`: direct chats with contacts, groups where I may
/// write), at most `MAX_FORWARD_MESSAGES`, in the order of the chat.
/// `hide_sender`: they go as mine, without «forwarded from». `comment`
/// goes first, as a text of its own. One result per chat
/// (`messenger_runtime::forward`).
#[tauri::command]
pub async fn messenger_forward(
    source_chat: String,
    message_ids: Vec<String>,
    targets: Vec<String>,
    hide_sender: bool,
    comment: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<messenger_runtime::ForwardResult>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger
            .runtime_unlocked()
            .await?
            .forward(&source_chat, &message_ids, &targets, hide_sender, comment.as_deref())
            .await
            .map_err(map_err)
    })
    .await
}

/// `fmt` as for a new text: an edit says how its text is written.
#[tauri::command]
pub async fn messenger_dm_edit(
    message_id: String,
    text: String,
    fmt: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let format = TextFormat::from_name(fmt.as_deref());
        messenger.runtime_unlocked().await?.dm_edit_as(&message_id, &text, format).await.map_err(map_err)
    })
    .await
}

/// Press the button with data `d` under the message `id` of a bot
/// (internal/platform-spec.md §9.7): the press goes to the bot, the message
/// comes back with `pressed`, and nothing else happens in the app.
/// Refusals reach the UI as `press_unknown`, `press_no_button`,
/// `press_not_bot`, `press_pending` (pressed less than 30 s ago, no edit
/// since) and the codes of the chat.
#[tauri::command]
pub async fn messenger_press(id: String, d: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime_unlocked().await?.dm_press(&id, &d).await.map_err(map_err) }).await
}

/// Put an emoji on a message, or take mine back. Refusals reach the UI as
/// `reaction_limit`, `reaction_invalid` and the codes of the chat.
#[tauri::command]
pub async fn messenger_dm_react(
    message_id: String,
    emoji: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.dm_react(&message_id, &emoji).await.map_err(map_err)
    })
    .await
}

/// An emoji was picked in the composer: it counts among the ones I use most.
#[tauri::command]
pub async fn messenger_emoji_used(emoji: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.emoji_used(&emoji).await.map_err(map_err)
}

/// The emoji I use most, on any of my devices.
#[tauri::command]
pub async fn messenger_emoji_top(n: u32, messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<String>> {
    messenger.runtime()?.emoji_top(n as usize).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_dm_delete(
    message_id: String,
    for_everyone: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.dm_delete(&message_id, for_everyone).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_dm_retry(message_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime_unlocked().await?.dm_retry(&message_id).await.map_err(map_err)
}

// ─── DM relationship ────────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_dm_relation(
    peer: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<RelationView> {
    messenger.runtime()?.dm_relation(&peer).await.map_err(map_err)
}

/// `action`: request | accept | decline | block | unblock | remove. A
/// `request` may carry `invite` (the secret of the peer's invitation: a
/// link pasted, a code said, a QR scanned) and `text` (the first message
/// that goes with it): the peer's device lets me in without a request.
#[tauri::command]
pub async fn messenger_dm_action(
    peer: String,
    action: String,
    invite: Option<String>,
    text: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<RelationView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        if action == "request" && (invite.is_some() || text.is_some()) {
            return messenger.runtime()?.dm_request(&peer, invite.as_deref(), text.as_deref()).await.map_err(map_err);
        }
        let action = match action.as_str() {
            "request" => DmAction::Request,
            "accept" => DmAction::Accept,
            "decline" => DmAction::Decline,
            "block" => DmAction::Block,
            "unblock" => DmAction::Unblock,
            "remove" => DmAction::Remove,
            other => return Err(AppError::Other(format!("unknown action: {other}"))),
        };
        messenger.runtime()?.dm_act(&peer, action).await.map_err(map_err)
    })
    .await
}

// ─── Groups ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_groups_list(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<GroupView>> {
    messenger.runtime()?.group_list().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_group_get(
    group_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    messenger.runtime()?.group_get(&group_id).await.map_err(map_err)
}

/// `kind`: public | private. `server`: the id of the private server the
/// group lives on; none for the home set.
#[tauri::command]
pub async fn messenger_group_create(
    kind: String,
    name: String,
    about: Option<String>,
    history_for_new: Option<bool>,
    server: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let kind = match kind.as_str() {
            "public" => GroupKind::Public,
            "private" => GroupKind::Private,
            other => return Err(AppError::Other(format!("unknown group kind: {other}"))),
        };
        messenger
            .runtime()?
            .group_create(kind, &name, about.as_deref().unwrap_or(""), history_for_new.unwrap_or(true), server.as_deref())
            .await
            .map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_group_invite(
    group_id: String,
    who: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<InviteView> {
    messenger.runtime()?.group_invite(&group_id, &who).await.map_err(map_err)
}

/// `direction`: in (for me) | out (sent by me).
#[tauri::command]
pub async fn messenger_group_invites(
    direction: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<InviteView>> {
    messenger.runtime()?.group_invites(&direction).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_group_answer_invite(
    invite_id: String,
    accept: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.group_answer_invite(&invite_id, accept).await.map_err(map_err)
}

/// Open a `veydan://group/…` link: join a public group, ask a private one.
#[tauri::command]
pub async fn messenger_group_open_link(
    link: String,
    note: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_open_link(&link, note.as_deref().unwrap_or("")).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_group_answer_request(
    group_id: String,
    requester: String,
    approve: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_answer_request(&group_id, &requester, approve).await.map_err(map_err)
    })
    .await
}

/// `action` is an operation as the log writes it: `{"op":"remove","who":…}`,
/// `ban`, `unban`, `set_role` (+ `role`), `set_muted` (+ `muted`),
/// `edit_settings`, `transfer_ownership` (+ `to`), `leave`, `disband`.
#[tauri::command]
pub async fn messenger_group_act(
    group_id: String,
    action: serde_json::Value,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let body: GroupOp = serde_json::from_value(action).map_err(|e| AppError::Other(format!("group action: {e}")))?;
        messenger.runtime()?.group_act(&group_id, body).await.map_err(map_err)
    })
    .await
}

/// Make the part `rect` of the prepared picture (`messenger_avatar_prepare`)
/// the picture of a group I manage; the group as it is now.
#[tauri::command]
pub async fn messenger_group_avatar_set(
    group_id: String,
    token: String,
    rect: messenger_runtime::CropRect,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_avatar_set(&group_id, &token, rect).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_group_avatar_remove(
    group_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_avatar_remove(&group_id).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_group_rotate_link(
    group_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<GroupView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_rotate_link(&group_id).await.map_err(map_err)
    })
    .await
}

/// The link of the group as a QR code (SVG).
#[tauri::command]
pub async fn messenger_group_link_qr(
    group_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<String> {
    messenger.runtime()?.group_link_qr(&group_id).await.map_err(map_err)
}

/// Remove from this device a group I am no longer in, and from the archive.
#[tauri::command]
pub async fn messenger_group_forget(
    group_id: String,
    messenger: tauri::State<'_, MessengerState>,
    app: tauri::AppHandle,
) -> CmdResult<()> {
    messenger.runtime()?.group_forget(&group_id).await.map_err(map_err)?;
    crate::sync::group_forgotten(&app, &group_id).await;
    Ok(())
}

/// «Load earlier» in a group: the newest `limit` events before `before`
/// from the relays. How many of them this device lacked; the UI then
/// reads the messages before `before` again.
#[tauri::command]
pub async fn messenger_group_history(
    group: String,
    before: i64,
    limit: Option<u32>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<u32> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.group_history(&group, before, limit.unwrap_or(200)).await.map_err(map_err)
    })
    .await
}

/// «Load earlier» in a direct chat (`dm:<hex>`, `dm:<hex>@<server id>`):
/// older pages of the inbox of its server from the relays, until the chat
/// has messages older than `before` (its oldest shown; now, for none) or
/// the relays have nothing older (`end`). The UI then reads the messages
/// before `before` again.
#[tauri::command]
pub async fn messenger_dm_history(
    chat: String,
    before: i64,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_runtime::DmHistoryPage> {
    messenger.runtime()?.dm_history(&chat, before).await.map_err(map_err)
}

/// Hex keys of everyone I block.
#[tauri::command]
pub async fn messenger_dm_blocked(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<String>> {
    messenger.runtime()?.dm_blocked().await.map_err(map_err)
}

// ─── Media ──────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn messenger_media_servers(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<MediaServerView>> {
    messenger.runtime()?.media_servers().await.map_err(map_err)
}

/// Add or update a blob server. The S3 secret goes to the vault and never
/// comes back to the UI.
#[tauri::command]
pub async fn messenger_media_server_put(
    input: MediaServerInput,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MediaServerView> {
    messenger.runtime()?.media_server_put(input).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_media_server_remove(id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.media_server_remove(&id).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_media_server_set_enabled(
    id: String,
    enabled: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.media_server_set_enabled(&id, enabled).await.map_err(map_err)
}

/// Checks credentials, prepares the bucket, writes and reads a probe.
#[tauri::command]
pub async fn messenger_media_server_check(id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.media_server_check(&id).await.map_err(map_err)
}

/// Attach a local file; returns the placeholder message immediately. A
/// photo is made smaller first to `quality`: `sd` (left out or unknown),
/// `hd`, or `full`, the file as it is (`messenger_runtime::PhotoQuality`).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn messenger_dm_send_file(
    to: String,
    path: String,
    caption: Option<String>,
    // `md` when the caption is written in Markdown.
    caption_fmt: Option<String>,
    // The same for files picked together: they are shown as one album.
    batch: Option<String>,
    // The place of the file among those of `batch`, from 0.
    pos: Option<u32>,
    quality: Option<String>,
    // A frame the UI took from a video, shown before the file is fetched.
    poster: Option<messenger_runtime::Poster>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // iOS names the picked file by a `file://` URL (`veydan_shell::picked_path`).
    let path = veydan_shell::picked_path(&path).into_owned();
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime_unlocked().await?;
        let handed = gallery::handed_over(&app, &path);
        let local = import_picked(&app, &path, rt.config().data_dir()).await?;
        if !handed && !was_picked(&app, &local, rt.config().data_dir()) {
            return Err(AppError::Other(NOT_PICKED.into()));
        }
        // The codecs that write a video anew, however the setup of the app
        // and the start of the runtime fell (`MessengerState::start` hands
        // them over too).
        rt.set_video_transcoder(platform_transcoder(&app));
        rt.dm_send_file_with(
            &to,
            &local,
            caption.as_deref(),
            TextFormat::from_name(caption_fmt.as_deref()),
            batch.as_deref().map(|b| (b, pos)),
            messenger_runtime::PhotoQuality::of_name(quality.as_deref()),
            poster,
        )
            .await
            .map_err(map_err)
    })
    .await
}

/// A picked file as the composer holds it until it is sent: a local path
/// and, for a picture, what it looks like. Android's `content://` is copied
/// in first. Only what the user picked is read: that copy, or a path the
/// computer's picker has let in. A file over 1 GiB is refused
/// (`err.file_too_large`), a `content://` one before it is copied and
/// with the name its source gives (`err.file_too_large: IMG_1.mp4`).
///
/// A photo of a format not every client shows (HEIC) is written as a JPEG
/// in place of the copy (`messenger_media::common`; a phone only): it is a
/// photo from here on, `IMG_1.jpg`. One the phone cannot read stays as it
/// is and goes as a file, said by `note` (`unsupported_format`). `as_file`
/// (the item «Файл»): the file goes as it is, whatever it is. A shot of
/// the camera is deleted from the cache once the import is through, never
/// before: a copy that failed (no room, a read that broke off) leaves it
/// where it was. `whole` (the editor of a picked picture opens it): the
/// answer's `preview` is the picture itself as a `data:` url, which
/// otherwise only a small picture is (`MessengerRuntime::picked`).
#[tauri::command]
pub async fn messenger_media_import(
    path: String,
    as_file: Option<bool>,
    whole: Option<bool>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Picked> {
    // iOS names the picked file by a `file://` URL (`veydan_shell::picked_path`).
    let path = veydan_shell::picked_path(&path).into_owned();
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let imported = async {
            let rt = messenger.runtime_unlocked().await?;
            let copied = gallery::handed_over(&app, &path);
            let local = import_picked(&app, &path, rt.config().data_dir()).await?;
            if !copied && !was_picked(&app, &local, rt.config().data_dir()) {
                return Err(AppError::Other(NOT_PICKED.into()));
            }
            // Only a copy of the app's own is converted: the user's file is never touched.
            let (local, note) = if copied && as_file != Some(true) {
                common_step(local, platform_decoder(&app).as_deref()).await
            } else {
                (local, None)
            };
            let mut view = picked_view(&app, &rt, &local).await?;
            view.note = note;
            if whole == Some(true) && view.picked.preview.is_none() {
                view.picked.preview = rt.picked_whole(&local).await.map_err(map_err)?;
            }
            Ok(view)
        };
        then_forget(imported.await, gallery::forget_capture(&app, &path)).await
    })
    .await
}

/// `note` of a picked photo the phone could not convert: it goes as a file.
const NOTE_UNSUPPORTED: &str = "unsupported_format";

/// What a picked video becomes at `quality` (`sd`, `hd`, `full`; `sd`
/// when unknown), for the page to say before it is sent
/// (`messenger_media::video::Estimate`, snake_case): whether this device
/// writes videos anew at all, whether this one goes as it is, its size,
/// about how large it comes out, and its length. Read by the platform's
/// transcoder where there is one (a phone), once while the file stays as
/// it is (`ProbeCache`); a computer answers that it goes as it is. Never
/// an error: whatever cannot be read goes as it is. Only a file the user
/// picked is read, as `messenger_dm_send_file` takes it (`was_picked`:
/// the copy `messenger_media_import` made, a path the picker let in);
/// any other path, and an empty one, which asks only whether the device
/// has a transcoder, is answered without touching it, its size 0. A
/// channel asks `channel_video_plan`, which knows its own copies.
#[tauri::command]
pub async fn messenger_video_plan(
    path: String,
    quality: Option<String>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<messenger_media::video::Estimate> {
    use messenger_media::video::{self, Estimate, ProbeCache};
    let path = std::path::PathBuf::from(veydan_shell::picked_path(&path).into_owned());
    let quality = messenger_runtime::PhotoQuality::of_name(quality.as_deref());
    let data_dir = messenger.config.data_dir().to_path_buf();
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let transcoder = platform_transcoder(&app);
        if path.as_os_str().is_empty() || !was_picked(&app, &path, &data_dir) {
            return Ok(Estimate::unread(transcoder.is_some()));
        }
        Ok(video::estimate(transcoder.as_deref(), &path, quality, ProbeCache::shared()).await)
    })
    .await
}

/// What a picked photo becomes at `quality` (`sd`, `hd`, `full`; `sd`
/// when unknown), for the page to say before it is sent
/// (`messenger_runtime::PhotoPlan`, snake_case): whether it goes as it
/// is, its size, the exact size that goes, and the picture that goes. The
/// photo is made smaller now, at that level, into `outgoing/` (one at a
/// time with the uploads), and the answer comes once it is made (a moment
/// on a phone); `messenger_dm_send_file` at that level takes that very
/// file. Asked again, or for another level and back, nothing is made
/// twice. Never an error: whatever cannot be read goes as it is. Only a
/// file the user picked is read, as `messenger_video_plan` checks it
/// (`was_picked`); any other path, an empty one, and a locked messenger
/// are answered without touching it, its size 0. A channel asks
/// `channel_photo_plan`.
#[tauri::command]
pub async fn messenger_photo_plan(
    path: String,
    quality: Option<String>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<PhotoPlanView> {
    use messenger_runtime::PhotoPlan;
    let path = std::path::PathBuf::from(veydan_shell::picked_path(&path).into_owned());
    let quality = messenger_runtime::PhotoQuality::of_name(quality.as_deref());
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let unread = || PhotoPlanView { plan: PhotoPlan::unread(), thumb: None };
        let Ok(rt) = messenger.runtime_unlocked().await else { return Ok(unread()) };
        if path.as_os_str().is_empty() || !was_picked(&app, &path, rt.config().data_dir()) {
            return Ok(unread());
        }
        let plan = rt.photo_plan(&path, quality).await;
        // Read with the photo: nothing is decoded for it again.
        let thumb = rt.photo_thumb(&path, quality).await;
        Ok(PhotoPlanView { plan, thumb })
    })
    .await
}

/// The answer of `messenger_photo_plan`: the plan, and the preview of the
/// photo for its tile in the composer (a small JPEG as a `data:` url, the
/// one its message will carry), when it decodes. A picked photo is never
/// handed to the page whole.
#[derive(serde::Serialize)]
pub struct PhotoPlanView {
    #[serde(flatten)]
    plan: messenger_runtime::PhotoPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumb: Option<String>,
}

/// The user no longer wants the picked photo at `path` (a tile removed
/// from the tray, the tray emptied unsent, a photo replaced by its edit):
/// what `messenger_photo_plan` made of it, or is making, goes at every
/// level, so it holds no slot of a photo being sent
/// (`MessengerRuntime::photo_forget`). Never called for a file just sent;
/// one in the preparing stage would make its photo itself. Only a file
/// the user picked counts (`was_picked`); any other path, an empty one,
/// and a locked messenger do nothing. Never an error.
#[tauri::command]
pub async fn messenger_photo_forget(path: String, app: tauri::AppHandle, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    let path = std::path::PathBuf::from(veydan_shell::picked_path(&path).into_owned());
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let Ok(rt) = messenger.runtime_unlocked().await else { return Ok(()) };
        if !path.as_os_str().is_empty() && was_picked(&app, &path, rt.config().data_dir()) {
            rt.photo_forget(&path).await;
        }
        Ok(())
    })
    .await
}

/// The transcoder of videos the app keeps
/// (`messenger_media::video::PlatformTranscoder`); none on a computer.
pub(crate) fn platform_transcoder(app: &tauri::AppHandle) -> Option<Arc<dyn messenger_media::video::VideoTranscoder>> {
    app.try_state::<messenger_media::video::PlatformTranscoder>().map(|t| t.0.clone())
}

/// The decoder of the platform the app keeps (`gallery::offer_decoder`); none on a computer.
fn platform_decoder(app: &tauri::AppHandle) -> Option<Arc<dyn messenger_media::common::PictureConverter>> {
    app.try_state::<messenger_media::common::PlatformDecoder>().map(|d| d.0.clone())
}

/// The common step of every way a file comes into a chat's composer
/// (the pickers, the sheet, the camera, the clipboard; platform-spec 7.4):
/// the app's own copy of a photo of a format not every client shows is
/// written as a JPEG in its place; one the decoder cannot read stays and
/// is said by its note (`unsupported_format`). Only a copy of the app's is
/// given here.
async fn common_step(
    local: std::path::PathBuf,
    decoder: Option<&dyn messenger_media::common::PictureConverter>,
) -> (std::path::PathBuf, Option<&'static str>) {
    match messenger_media::common::to_common(&local, decoder).await {
        Common::Converted(jpeg) => (jpeg, None),
        Common::Unsupported => (local, Some(NOTE_UNSUPPORTED)),
        Common::AsIs => (local, None),
    }
}

/// What an import ended with; `forget` (the shot of the camera leaves the
/// cache) runs only once it went through: a failed one keeps its source.
async fn then_forget<T>(imported: CmdResult<T>, forget: impl std::future::Future<Output = ()>) -> CmdResult<T> {
    if imported.is_ok() {
        forget.await;
    }
    imported
}

/// A file in the composer as `messenger_media_import` gives it.
async fn picked_view(app: &tauri::AppHandle, rt: &MessengerRuntime, local: &Path) -> CmdResult<Picked> {
    let picked = rt.picked(local).await.map_err(map_err)?;
    // The webview reads a picked video by itself, for a frame of it, and a
    // picked picture when its editor opens it: neither crosses the bridge.
    let url = match picked.kind.as_str() {
        "video" | "image" if messenger_runtime::passive(&picked.mime) => app.state::<MediaServer>().url(local, &picked.mime).await,
        _ => None,
    };
    Ok(Picked { picked, url, note: None })
}

/// A file pasted into a chat that the webview handed over as bytes (a
/// screenshot, a picture copied in a browser): written to `outgoing/` and
/// picked from there, as `messenger_media_import` gives a picked file,
/// through the same common step (a HEIC of a phone's clipboard becomes a
/// JPEG, or goes as a file with its note). Base64: a phone's IPC has no
/// raw bodies. Up to `MAX_PASTE_BYTES` (`err.file_too_large`); a larger
/// file is attached by its path.
#[tauri::command]
pub async fn messenger_media_import_bytes(
    name: Option<String>,
    data_base64: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Picked> {
    // Four characters of base64 carry three bytes: refused before decoding.
    if data_base64.len() as u64 > messenger_runtime::media::MAX_PASTE_BYTES / 3 * 4 + 4 {
        return Err(AppError::Other("err.file_too_large".into()));
    }
    let bytes = B64.decode(data_base64.as_bytes()).map_err(|_| AppError::Other("the pasted file is not base64".into()))?;
    let rt = messenger.runtime_unlocked().await?;
    let (local, note) = import_pasted(&rt, name.as_deref(), &bytes, platform_decoder(&app).as_deref()).await?;
    let mut view = picked_view(&app, &rt, &local).await?;
    view.note = note;
    Ok(view)
}

/// Pasted bytes as the app's own copy in `outgoing/`, through the common step.
async fn import_pasted(
    rt: &MessengerRuntime,
    name: Option<&str>,
    bytes: &[u8],
    decoder: Option<&dyn messenger_media::common::PictureConverter>,
) -> CmdResult<(std::path::PathBuf, Option<&'static str>)> {
    let local = rt.import_pasted(name, bytes).await.map_err(map_err)?;
    Ok(common_step(local, decoder).await)
}

/// What a computer's clipboard holds for a chat when the webview handed
/// over nothing (WebKitGTK and WKWebView give no files on a paste): the
/// files copied in a file manager, each copied into `outgoing/`; else its picture
/// written as a PNG to `outgoing/`; else nothing. A phone answers nothing:
/// its clipboard is read by the page through the shell's bridge.
#[tauri::command]
pub async fn messenger_clipboard_paste(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<String>> {
    #[cfg(desktop)]
    {
        enum Held {
            Files(Vec<std::path::PathBuf>),
            Picture(u32, u32, Vec<u8>),
            TooLarge,
            Nothing,
        }
        let rt = messenger.runtime_unlocked().await?;
        let held = tokio::task::spawn_blocking(|| {
            let mut cb = arboard::Clipboard::new().map_err(AppError::io)?;
            if let Ok(files) = cb.get().file_list() {
                // uri-list entries are CRLF-terminated; arboard leaves the '\r' on the path
                let files: Vec<_> = files
                    .into_iter()
                    .map(|p| std::path::PathBuf::from(p.to_string_lossy().trim()))
                    .filter(|p| p.is_file())
                    .collect();
                if !files.is_empty() {
                    return Ok(Held::Files(files));
                }
            }
            Ok::<_, AppError>(match cb.get_image() {
                // Measured before the rows are copied once more.
                Ok(img) if (img.width as u64) * (img.height as u64) > messenger_runtime::media::MAX_CLIP_PIXELS => Held::TooLarge,
                Ok(img) => Held::Picture(img.width as u32, img.height as u32, img.bytes.into_owned()),
                Err(_) => Held::Nothing,
            })
        })
        .await
        .map_err(AppError::io)??;
        let data_dir = rt.config().data_dir().to_path_buf();
        let paths = match held {
            // Copied into `outgoing/` as a phone's `content://` is: the scope of fs, which
            // a page may write within too, never takes what the clipboard names.
            Held::Files(files) => {
                let mut copies = Vec::with_capacity(files.len());
                for path in files {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
                    let len = std::fs::metadata(&path).ok().map(|m| m.len());
                    let open: veydan_shell::Opener = std::sync::Arc::new(move || std::fs::File::open(&path));
                    let source = veydan_shell::FileSource { name, len, open };
                    copies.push(copy_picked(source, &data_dir, messenger_runtime::media::MAX_SEND_BYTES).await?);
                }
                copies
            }
            Held::Picture(w, h, rgba) => vec![rt.import_clipboard_picture(w, h, rgba).await.map_err(map_err)?],
            Held::TooLarge => return Err(AppError::Other("err.file_too_large".into())),
            Held::Nothing => vec![],
        };
        Ok(paths.into_iter().map(|p| p.to_string_lossy().into_owned()).collect())
    }
    #[cfg(mobile)]
    {
        let _ = messenger;
        Ok(vec![])
    }
}

/// A picked file as a local path. Desktop pickers give paths. Android gives
/// `content://` URIs that only the system can read, and the media plugin of
/// iOS files of its own in the app's cache or an item of the grid
/// (`gallery::handed_over`): those are copied into the messenger's own
/// folder first (the copy is also what the chat shows for a sent file).
async fn import_picked(app: &tauri::AppHandle, picked: &str, data_dir: &Path) -> CmdResult<std::path::PathBuf> {
    if !gallery::handed_over(app, picked) {
        let _ = (app, data_dir);
        return Ok(std::path::PathBuf::from(picked));
    }
    let src = gallery::source_of(app, picked).await?;
    let copied = match app.state::<veydan_shell::Shell>().open_source(&src) {
        Ok(source) => copy_picked(source, data_dir, messenger_runtime::media::MAX_SEND_BYTES).await,
        Err(e) => Err(e),
    };
    // An item of the grid written out for this copy goes at once, copied or not.
    if src != picked {
        gallery::forget_capture(app, &src).await;
    }
    copied
}

/// What a command answers for a path the user did not pick.
const NOT_PICKED: &str = "the file was not picked";

/// Whether the user picked `path`, a path that is not `content://`: the
/// computer's picker (or a drop on the window) has let it into the scope of
/// fs, or it is a file of `outgoing/` in the messenger's folder — the copy
/// of a `content://` file that `messenger_media_import` gave the composer.
fn was_picked(app: &tauri::AppHandle, path: &Path, data_dir: &Path) -> bool {
    use tauri_plugin_fs::FsExt;
    let scope = app.try_fs_scope();
    picked_path(path, data_dir, |p| scope.as_ref().is_some_and(|s| s.is_allowed(p)))
}

/// `was_picked` with the scope as `in_scope`. A path in `outgoing/` counts
/// once it is resolved: `..` and links that lead out of it do not.
fn picked_path(path: &Path, data_dir: &Path, in_scope: impl Fn(&Path) -> bool) -> bool {
    if in_scope(path) {
        return true;
    }
    let (Ok(path), Ok(outgoing)) = (std::fs::canonicalize(path), std::fs::canonicalize(data_dir.join("outgoing"))) else {
        return false;
    };
    path != outgoing && path.starts_with(&outgoing) && path.is_file()
}

/// A file too large to send, by the name its source gives: a `content://`
/// path says nothing a person reads.
fn too_large(name: &str) -> AppError {
    AppError::Other(format!("err.file_too_large: {name}"))
}

/// The picked file copied into `outgoing/` of the messenger's folder, under
/// the last segment of the name its source gives. One larger than `limit`
/// is refused, with that name: before the copy when its source tells its
/// size, else as soon as the copy grows past it (the copy goes).
async fn copy_picked(source: veydan_shell::FileSource, data_dir: &Path, limit: u64) -> CmdResult<std::path::PathBuf> {
    // The display name comes from another app: keep only its last segment.
    let name: String = source
        .name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let name = if name.trim().is_empty() || name.starts_with('.') { "file".to_string() } else { name };
    if source.len.is_some_and(|len| len > limit) {
        return Err(too_large(&name));
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = data_dir.join("outgoing").join(format!("{stamp:x}"));
    let dest = dir.join(&name);
    let out = dest.clone();
    tokio::task::spawn_blocking(move || -> CmdResult<()> {
        use std::io::Read;
        std::fs::create_dir_all(&dir).map_err(AppError::io)?;
        let input = (source.open)().map_err(AppError::io)?;
        let mut file = std::fs::File::create(&out).map_err(AppError::io)?;
        // One byte past the limit is enough to know.
        let copied = std::io::copy(&mut input.take(limit.saturating_add(1)), &mut file).map_err(AppError::io);
        if !matches!(copied, Ok(n) if n <= limit) {
            drop(file);
            let _ = std::fs::remove_dir_all(&dir);
            return Err(copied.err().unwrap_or_else(|| too_large(&name)));
        }
        Ok(())
    })
    .await
    .map_err(AppError::io)??;
    Ok(dest)
}

/// What `messenger_media_download` answers: `path` when the file is on
/// this device, `started` when a transfer of it runs or waits for its turn
/// (its row tells the rest); neither when an automatic download decided
/// not to start.
#[derive(serde::Serialize, Debug, PartialEq, Eq)]
pub struct MediaDownloadView {
    pub path: Option<String>,
    pub started: bool,
}

impl From<messenger_runtime::media::DownloadStart> for MediaDownloadView {
    fn from(s: messenger_runtime::media::DownloadStart) -> Self {
        use messenger_runtime::media::DownloadStart as S;
        match s {
            S::Here(p) => Self { path: Some(p.to_string_lossy().into_owned()), started: false },
            S::NotStarted => Self { path: None, started: false },
            S::Started => Self { path: None, started: true },
        }
    }
}

/// Fetch the attachment of a message. Answers at once: the transfer runs
/// on in the runtime and is followed by its `transfer.progress` events; no
/// command of the page is held for the length of a download.
#[tauri::command]
pub async fn messenger_media_download(
    message_id: String,
    manual: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MediaDownloadView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let s = messenger.runtime_unlocked().await?.media_download_start(&message_id, manual).await.map_err(map_err)?;
        Ok(MediaDownloadView::from(s))
    })
    .await
}

/// The attachment is on a server neither of the project nor of the user,
/// one only its sender named: it is fetched only by hand.
#[tauri::command]
pub async fn messenger_media_foreign_server(message_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<bool> {
    messenger.runtime()?.media_foreign_server(&message_id).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_media_transfer(
    message_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<TransferView>> {
    messenger.runtime()?.media_transfer(&message_id).await.map_err(map_err)
}

/// Every transfer that is not over (queued, running, waiting for its next
/// attempt, paused, failed), the newest first: the list of transfers and
/// the chip of a chat start from it, events keep it current.
#[tauri::command]
pub async fn messenger_media_transfers(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<TransferView>> {
    messenger.runtime()?.media_transfers().await.map_err(map_err)
}

/// "Retry all": what failed or what the closing of the app paused goes on,
/// never a pause the user made; only that of the chat `chat_id` when one is
/// named (the panel of a chat), else that of every chat. How many transfers
/// started again.
#[tauri::command]
pub async fn messenger_media_retry_failed(chat_id: Option<String>, messenger: tauri::State<'_, MessengerState>) -> CmdResult<u32> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move { messenger.runtime()?.media_retry_failed(chat_id.as_deref()).await.map_err(map_err) }).await
}

#[tauri::command]
pub async fn messenger_media_pause(transfer_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.media_pause(&transfer_id).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_media_resume(transfer_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.media_resume(&transfer_id).await.map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn messenger_media_cancel(transfer_id: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.media_cancel(&transfer_id).await.map_err(map_err)
    })
    .await
}

/// Save the attachment where the save dialog said: a `content://` document
/// the system opened (Android), or a path the dialog let into the scope of
/// fs (a computer: the dialog's `save` allows the file it returns). Any
/// other path is refused, so the webview cannot write where it likes.
#[tauri::command]
pub async fn messenger_media_save_as(
    message_id: String,
    dest: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    // The save dialog of iOS answers with a `file://` URL (`veydan_shell::picked_path`).
    let dest = veydan_shell::picked_path(&dest).into_owned();
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        use tauri_plugin_fs::FsExt;
        let rt = messenger.runtime_unlocked().await?;
        if dest.starts_with("content://") {
            // Android: the destination is a document the system opens for us.
            let src = rt
                .media_local_path(&message_id)
                .await
                .map_err(map_err)?
                .ok_or_else(|| AppError::Other("err.not_downloaded".into()))?;
            return tokio::task::spawn_blocking(move || -> CmdResult<()> {
                use tauri_plugin_fs::{FilePath, FsExt, OpenOptions};
                let url = tauri::Url::parse(&dest).map_err(AppError::other)?;
                let mut opts = OpenOptions::new();
                opts.write(true).truncate(true);
                let mut out = app.fs().open(FilePath::Url(url), opts).map_err(AppError::io)?;
                // A picture is saved without its metadata, as on a computer.
                messenger_media::download::write_saved(&src, &mut out).map_err(AppError::io)?;
                Ok(())
            })
            .await
            .map_err(AppError::io)?;
        }
        if !app.try_fs_scope().is_some_and(|s| s.is_allowed(Path::new(&dest))) {
            return Err(AppError::Other("the place to save was not picked".into()));
        }
        rt.media_save_as(&message_id, Path::new(&dest)).await.map_err(map_err)
    })
    .await
}

/// Inline preview (`data:` url) for images, audio and video that are on
/// this device and small enough; `null` otherwise.
#[tauri::command]
pub async fn messenger_media_data_url(
    message_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<String>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.media_data_url(&message_id).await.map_err(map_err)
    })
    .await
}

/// Local path of the attachment if present (to open or reveal it).
#[tauri::command]
pub async fn messenger_media_local_path(
    message_id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<String>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let p = messenger.runtime_unlocked().await?.media_local_path(&message_id).await.map_err(map_err)?;
        Ok(p.map(|p| p.to_string_lossy().into_owned()))
    })
    .await
}

/// A picked file as `messenger_media_import` gives it: a video and a
/// picture also with the address the webview reads the file at
/// (`MediaServer`), for a frame of the video and for the picture's editor.
#[derive(serde::Serialize)]
pub struct Picked {
    #[serde(flatten)]
    picked: messenger_runtime::PickedView,
    url: Option<String>,
    /// What the composer tells of it: `unsupported_format`, a photo that goes as a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
}

/// The address the webview reads the attachment of a message at, when it
/// is on this device and of a type a webview shows passively: a video
/// plays and seeks from the file however large it is, a picture shows
/// without a copy in memory. Only that file is given a name
/// (`MediaServer`). `display`: what a conversation shows of it, a large
/// picture as the copy made for showing (`media_display`: the answer
/// comes once it is made), and with `tile` the smaller copy a tile of an
/// album shows; the viewer asks for the file itself.
#[tauri::command]
pub async fn messenger_media_url(
    message_id: String,
    display: Option<bool>,
    tile: Option<bool>,
    server: tauri::State<'_, MediaServer>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<String>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime_unlocked().await?;
        let shown = if display == Some(true) { rt.media_display(&message_id, tile == Some(true)).await } else { rt.media_playable(&message_id).await };
        let Some((path, mime)) = shown.map_err(map_err)? else { return Ok(None) };
        Ok(server.url(&path, &mime).await)
    })
    .await
}

/// Open a link from a message in the system browser. http(s) only; the
/// opener never goes through a shell.
#[tauri::command]
pub async fn messenger_open_url(url: String, app: tauri::AppHandle) -> CmdResult<()> {
    let url = url.trim();
    let ok = (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= 2048
        && !url.chars().any(|c| c.is_control() || c.is_whitespace());
    if !ok {
        return Err(AppError::Other("only http(s) links can be opened".into()));
    }
    open_external(&app, url, false)
}

// ─── Links ──────────────────────────────────────────────────────────────────

/// What each link leads to, in the order asked. Takes `veydan://…`,
/// `npub1…` and `nostr:npub1…`; anything else comes back as `invalid`.
#[tauri::command]
pub async fn messenger_links_inspect(
    links: Vec<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Vec<LinkView>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.links_inspect(&links).await.map_err(map_err)
    })
    .await
}

/// The link the system handed to the app (a `veydan://…` clicked outside
/// it, `veydan_shell::links`), once: its card, or why it is not opened from
/// outside. Asked at the start of the page and after every
/// `links://incoming`. While the messenger cannot read it (locked, not
/// started) the link stays with the shell, and this answers the error.
#[tauri::command]
pub async fn messenger_link_incoming(
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<LinkView>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let runtime = messenger.runtime()?;
        let Some(link) = veydan_shell::links::take(&app) else {
            return Ok(None);
        };
        runtime.link_incoming(&link).await.map(Some).map_err(map_err)
    })
    .await
}

/// The `veydan://contact/…` link of a person, to share. With `server` (a
/// private server of mine), the link of the private chat there: it carries
/// the server's card (`srv=`) and names its relay alone.
#[tauri::command]
pub async fn messenger_contact_link(
    pubkey: String,
    server: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<String> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.contact_link_on(&parse_pubkey(&pubkey)?, None, server.as_deref()).await.map_err(map_err)
    })
    .await
}

/// My link of the private chat on private server `server` of mine, with
/// its invitation, as a QR code (SVG).
#[tauri::command]
pub async fn messenger_private_link_qr(server: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<String> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.private_link_qr(&server).await.map_err(map_err)
    })
    .await
}

/// Title, description and picture of an https page. Asks the page: call
/// it when the user pressed the button, never when a message is shown.
#[tauri::command]
pub async fn messenger_link_preview(
    url: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<LinkPreview> {
    messenger.runtime()?.link_preview(&url).await.map_err(map_err)
}

/// Open the attachment of a message with the system's default application.
#[tauri::command]
pub async fn messenger_media_open(
    message_id: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let path = messenger
            .runtime_unlocked()
            .await?
            .media_local_path(&message_id)
            .await
            .map_err(map_err)?
            .ok_or_else(|| AppError::Other("err.not_downloaded".into()))?;
        // A received file is untrusted: only what its viewer shows is opened,
        // anything else is shown in its folder, never launched.
        if !opens_in_place(&path) {
            return reveal(&app, &path);
        }
        open_external(&app, &path.to_string_lossy(), true)
    })
    .await
}

/// File types the system opens in a viewer that runs nothing: pictures,
/// video, sound, PDF and plain text. The name is the sender's, so the list
/// says what may open; a shortcut, a script, a page or a type this list
/// does not know is only shown in its folder.
const OPENABLE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "avif", "mp4", "mov", "webm", "mkv", "m4v", "mp3", "m4a",
    "aac", "ogg", "opus", "wav", "flac", "pdf", "txt",
];

/// Whether `messenger_media_open` lets the system open `path` (else it is revealed).
fn opens_in_place(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    OPENABLE_EXTENSIONS.contains(&ext.as_str())
}

#[cfg(desktop)]
fn reveal(app: &tauri::AppHandle, path: &Path) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    app.opener().reveal_item_in_dir(path).map_err(|e| AppError::Other(e.to_string()))
}

#[cfg(not(desktop))]
fn reveal(_app: &tauri::AppHandle, _path: &Path) -> CmdResult<()> {
    Err(AppError::Other("not available on this platform".into()))
}

#[cfg(desktop)]
fn open_external(app: &tauri::AppHandle, target: &str, is_path: bool) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let res = if is_path {
        app.opener().open_path(target, None::<&str>)
    } else {
        app.opener().open_url(target, None::<&str>)
    };
    res.map_err(|e| AppError::Other(e.to_string()))
}

/// A phone: a link goes to the system's browser (an intent); a received
/// file is not opened by another app from here.
#[cfg(not(desktop))]
fn open_external(app: &tauri::AppHandle, target: &str, is_path: bool) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    if is_path {
        return Err(AppError::Other("not available on this platform".into()));
    }
    app.opener().open_url(target, None::<&str>).map_err(|e| AppError::Other(e.to_string()))
}

/// What the recorder in the UI produced. Bytes travel as base64: mobile
/// IPC has no raw bodies, and recordings are small.
#[derive(Deserialize)]
pub struct RecordingInput {
    /// `voice` | `circle`
    pub kind: String,
    pub mime: String,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub waveform: Option<Vec<u8>>,
    pub data_base64: String,
}

/// Send a voice message or a video circle recorded in the app.
#[tauri::command]
pub async fn messenger_dm_send_recording(
    to: String,
    recording: RecordingInput,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<MessageView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let kind = MediaKind::parse(&recording.kind).ok_or_else(|| AppError::Other("unknown recording kind".into()))?;
        let bytes = B64
            .decode(recording.data_base64.as_bytes())
            .map_err(|_| AppError::Other("recording is not base64".into()))?;
        let rec = Recording {
            kind,
            mime: recording.mime,
            duration_ms: recording.duration_ms,
            waveform: recording.waveform,
            bytes,
        };
        messenger.runtime_unlocked().await?.dm_send_recording(&to, rec, None).await.map_err(map_err)
    })
    .await
}

/// Let the webview answer microphone and camera requests (WebKitGTK denies
/// them unless the app does; other webviews ask the user themselves).
#[tauri::command]
pub fn messenger_media_grant_access(
    window: tauri::WebviewWindow,
    shell: tauri::State<'_, veydan_shell::Shell>,
) -> CmdResult<()> {
    shell.grant_media_access(&window)
}

#[tauri::command]
pub async fn messenger_relays_remove(url: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.relays().remove_user(&url).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_relays_set_enabled(
    url: String,
    enabled: bool,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.relays().set_enabled(&url, enabled).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_relays_set_silent(enabled: bool, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.relays().set_silent(enabled).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_manifest_info(messenger: tauri::State<'_, MessengerState>) -> CmdResult<ManifestInfo> {
    messenger.runtime()?.relays().manifest_info().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_manifest_set_region(
    region: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<()> {
    messenger.runtime()?.relays().set_region(&region).await.map_err(map_err)
}

/// Use the project's servers: its signed manifest, or the built-in one.
#[tauri::command]
pub async fn messenger_servers_use_veydan(messenger: tauri::State<'_, MessengerState>) -> CmdResult<ManifestCheck> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.servers_use_veydan().await.map_err(map_err)
    })
    .await
}

/// Use only the user's own servers; nothing is asked of the project.
#[tauri::command]
pub async fn messenger_servers_use_own(messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.servers_use_own().await.map_err(map_err)
    })
    .await
}

/// Remove a private server (its id, the one `<npub|hex>@<id>` names) here
/// and on every device of mine, with its chats; `server_unknown` for an id
/// that is no private server of this device.
#[tauri::command]
pub async fn messenger_server_remove(id: String, messenger: tauri::State<'_, MessengerState>, app: tauri::AppHandle) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.server_remove_private(&id).await.map_err(map_err)?;
        // What the archive held of its private chats here goes with it; the
        // storage keeps the segments for the server put in again.
        crate::sync::server_forgotten(&app, &id).await;
        Ok(())
    })
    .await
}

/// What the server of a link is (a server card, or the link of a person or
/// a group with `srv=`), before anything is added: the dialog «Добавить
/// сервер?» shows it. `server_link_none` for a link that carries none.
#[tauri::command]
pub async fn messenger_server_preview(link: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<ServerPreview> {
    messenger.runtime()?.server_preview(&link).await.map_err(map_err)
}

/// Add the server of a link after the user said yes: a private server here
/// and on every device of mine (one of the home set is left as it is). Its id.
#[tauri::command]
pub async fn messenger_server_accept(link: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<String> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.server_accept(&link).await.map_err(map_err)
    })
    .await
}

/// Join private server `id` of mine with the invite `code` of its admin
/// (a server of its members, internal/messenger-wire.md, «Режимы доступа
/// сервера»). Its errors are the words the UI reads:
/// `server_invite_invalid`, `server_invite_used`, `server_invite_expired`,
/// `server_join_failed` (and `server_unknown`). The code is never kept.
#[tauri::command]
pub async fn messenger_server_join(id: String, code: String, messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime_unlocked().await?.server_join(&id, &code).await.map_err(map_err)
    })
    .await
}

/// Open the private chat with `peer` on private server `server_id` of mine,
/// approved on my side and told at once (with the secret of the link's
/// invitation, when it has one), so the peer's side opens too.
#[tauri::command]
pub async fn messenger_contact_open_private(
    peer: String,
    server_id: String,
    invite: Option<String>,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<ChatView> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger
            .runtime_unlocked()
            .await?
            .contact_open_private(&peer, &server_id, invite.as_deref())
            .await
            .map_err(map_err)
    })
    .await
}

/// My private servers, without their keys.
#[tauri::command]
pub async fn messenger_servers_private(messenger: tauri::State<'_, MessengerState>) -> CmdResult<Vec<PrivateServerView>> {
    messenger.runtime()?.servers_private_view().await.map_err(map_err)
}

/// Ask the project for a newer manifest now. `None` with the own servers.
#[tauri::command]
pub async fn messenger_manifest_refresh(
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<Option<ManifestCheck>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        messenger.runtime()?.manifest_refresh(true).await.map_err(map_err)
    })
    .await
}

// ─── The way to the servers: directly, or through a bridge ──────────────────

#[tauri::command]
pub async fn messenger_net_status(messenger: tauri::State<'_, MessengerState>) -> CmdResult<NetStatus> {
    messenger.runtime()?.net_status().await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_net_set_mode(
    mode: NetMode,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<NetStatus> {
    messenger.runtime()?.net_set_mode(mode).await.map_err(map_err)
}

/// Try the direct way and a bridge now.
#[tauri::command]
pub async fn messenger_net_check(messenger: tauri::State<'_, MessengerState>) -> CmdResult<NetCheck> {
    messenger.runtime()?.net_check().await.map_err(map_err)
}

/// Add a bridge by its link (`veydan://vlink/…`) or its reference.
#[tauri::command]
pub async fn messenger_net_bridge_add(
    bridge: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<NetStatus> {
    messenger.runtime()?.net_bridge_add(&bridge).await.map_err(map_err)
}

#[tauri::command]
pub async fn messenger_net_bridge_remove(
    id: String,
    messenger: tauri::State<'_, MessengerState>,
) -> CmdResult<NetStatus> {
    messenger.runtime()?.net_bridge_remove(&id).await.map_err(map_err)
}

/// "Not now" to the offer of a bridge.
#[tauri::command]
pub async fn messenger_net_offer_dismiss(messenger: tauri::State<'_, MessengerState>) -> CmdResult<()> {
    messenger.runtime()?.net_offer_dismiss().await.map_err(map_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell asks for the manifest itself in the products without the
    /// messenger, and checks what the messenger gives it, with the key and
    /// at the places of the messenger: one key, one list.
    #[test]
    fn the_shell_reads_the_manifest_by_the_messengers_key_and_places() {
        assert_eq!(veydan_shell::required::PROJECT_MANIFEST_PUBKEY, messenger_runtime::PROJECT_MANIFEST_PUBKEY);
        assert_eq!(veydan_shell::required::MANIFEST_URLS, messenger_runtime::MANIFEST_URLS);
    }

    /// The app is the host that turns the post-quantum protection on by
    /// itself (decision D27): the runtime does so only on this word of its
    /// configuration, which a bot and a tool do not give.
    #[test]
    fn the_app_turns_the_protection_on_by_itself() {
        assert!(config_at("data").pq_auto);
        assert!(!MessengerConfig::new("data").pq_auto);
    }

    /// The messenger asks the project for the manifest with the Veydan
    /// servers only: with its own servers, or none chosen yet, the shell asks.
    #[test]
    fn the_shell_asks_unless_the_messenger_has_the_veydan_servers() {
        use messenger_runtime::ServersMode;
        assert!(messenger_asks_for_the_manifest(Some(ServersMode::Veydan)));
        assert!(!messenger_asks_for_the_manifest(Some(ServersMode::Own)));
        assert!(!messenger_asks_for_the_manifest(None));
    }

    /// Only a value of the vault that no key of this device opens is
    /// `Crypto` to the messenger (stored and unreadable, written over by
    /// an explicit reset); a closed vault is `SecretsLocked`, and every
    /// other failure — the database, a value under a replaced key that is
    /// still closed — is `Storage`, which says nothing of what it holds.
    #[test]
    fn only_a_value_no_key_opens_is_crypto() {
        use veydan_lock::BoxFailure;
        assert!(matches!(lock_box::error(BoxFailure::Undecryptable), MessengerError::Crypto(_)));
        assert!(matches!(lock_box::error(BoxFailure::Store("busy".into())), MessengerError::Storage(_)));
        assert!(matches!(lock_box::error(BoxFailure::Locked), MessengerError::SecretsLocked));
        // The text of the box is kept: the reset of the secret tells a
        // replaced key that waits by it (`pq::reset_refusal`).
        let waits = format!("{} (1 waiting)", veydan_lock::ERR_REPLACED_WAITS);
        let kept = lock_box::error(BoxFailure::Store(waits.clone()));
        assert!(matches!(kept, MessengerError::Storage(m) if m == waits));
    }

    /// Review round 4, m6: a stored key that reads and is another
    /// account's reaches the screens as the stable code
    /// `identity_other_account` (the message of `other`, as the refusals
    /// of the messenger go), not as English text; a value that went bad
    /// stays the text it was.
    #[test]
    fn a_key_of_another_account_is_told_by_its_code() {
        let told = |e: MessengerError| match map_err(e) {
            AppError::Other(m) => m,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            told(MessengerError::Crypto("stored secret does not match identity".into())),
            "identity_other_account"
        );
        assert_eq!(told(MessengerError::Crypto("bad value".into())), "crypto error: bad value");
        assert_eq!(told(MessengerError::Invalid("dm_waiting_approval".into())), "dm_waiting_approval");
    }

    /// The box `messenger` of a lock as the messenger's store, without the
    /// app: the very mapping of `HostSecretStore` (`lock_box`).
    struct LockBox(Arc<Lock>);

    #[async_trait]
    impl SecretStore for LockBox {
        async fn get(&self, key: &str) -> messenger_core::Result<Option<Zeroizing<Vec<u8>>>> {
            lock_box::get(self.0.secret_box(SECRET_BOX), key).await
        }

        async fn put(&self, key: &str, value: &[u8]) -> messenger_core::Result<()> {
            lock_box::put(self.0.secret_box(SECRET_BOX), key, value).await
        }

        async fn delete(&self, key: &str) -> messenger_core::Result<()> {
            lock_box::delete(self.0.secret_box(SECRET_BOX), key).await
        }

        async fn is_unlocked(&self) -> bool {
            self.0.secret_box(SECRET_BOX).is_unlocked()
        }
    }

    /// The chunks of a chat file are brief only for an account that keeps
    /// its media above none and below the free days; no account (the free
    /// days), a seam that fails (`None`), more and no limit go as bytes.
    #[test]
    fn the_chunks_of_a_chat_file_are_brief_only_below_the_free_days() {
        use messenger_media::backend::{BRIEF_TYPE, CHUNK_TYPE};
        for days in [3, 7, 13] {
            assert_eq!(chunk_type_of(Some(days)), BRIEF_TYPE, "{days}");
        }
        for days in [Some(veydan_shell::seams::FREE_MEDIA_RETENTION_DAYS), Some(365), Some(0), None] {
            assert_eq!(chunk_type_of(days), CHUNK_TYPE, "{days:?}");
        }
    }

    /// The way the vault of this device is reset since 2026-12-09: only a
    /// vault the lock does not open. Another device changed the PIN while
    /// this one was locked — the same key under a wrap 1357 does not open
    /// — and this one keeps its own lock: a mismatch, nothing at hand reads
    /// the box. The reset refuses while the key of the messenger is in it
    /// unread; the person gives that up with the word (no recovery key to
    /// hand), and the reset runs.
    async fn give_up_and_reset(db: &sqlx::Pool<sqlx::Sqlite>, lock: &Lock) {
        lock.lock();
        let hash: Option<String> = sqlx::query_scalar("SELECT lock_hash FROM password_vault")
            .fetch_one(db)
            .await
            .unwrap();
        let theirs = Lock::new(db.clone());
        theirs.open_default().await.unwrap();
        assert!(theirs.unlock("1357").await.unwrap());
        theirs.set(Some("9999".into()), Some("1357".into()), Some("pin".into()), None).await.unwrap();
        sqlx::query("UPDATE password_vault SET lock_hash = ?").bind(hash).execute(db).await.unwrap();
        lock.refresh_after_sync().await;
        assert!(lock.unlock("1357").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        assert_eq!(
            lock.reset("1357", false, |_| Box::pin(async { Ok(()) })).await.unwrap_err(),
            veydan_lock::Error::SecretsUnread
        );
        lock.give_up_unread(veydan_lock::GIVE_UP_WORD, Some("1357"), true).await.unwrap();
        lock.reset("1357", true, |_| Box::pin(async { Ok(()) })).await.unwrap();
    }

    /// A reset that carries: another device changed the PIN while this one
    /// was open and held the key, so the key of the messenger moves to the
    /// new key of the reset, and the identity stays (2026-12-09: a reset
    /// empties no box; it carries what it reads or is refused).
    #[tokio::test]
    async fn a_reset_that_carries_the_key_of_the_vault_keeps_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        // The data file as the shell opens it: the tables of the core and of the lock.
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        lock.set(Some("1357".into()), None, Some("pin".into()), None).await.unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone()))).await.unwrap();
        let created = rt.identity().create("backup words").await.unwrap();

        let hash: Option<String> = sqlx::query_scalar("SELECT lock_hash FROM password_vault")
            .fetch_one(&db)
            .await
            .unwrap();
        let theirs = Lock::new(db.clone());
        theirs.open_default().await.unwrap();
        assert!(theirs.unlock("1357").await.unwrap());
        theirs.set(Some("9999".into()), Some("1357".into()), Some("pin".into()), None).await.unwrap();
        sqlx::query("UPDATE password_vault SET lock_hash = ?").bind(hash).execute(&db).await.unwrap();
        lock.refresh_after_sync().await;
        let status = lock.status().await;
        assert_eq!(status.vault, "mismatch");
        assert!(status.reset_carries, "{status:?}");

        // The key of the row is carried: no recovery key is asked for.
        lock.reset("1357", false, |_| Box::pin(async { Ok(()) })).await.unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        forget_lost_identity(&rt).await;
        let kept = rt.identity().get().await.unwrap().expect("the identity stays");
        assert_eq!(kept.npub, created.identity.npub);
        assert!(rt.identity().load_keys().await.is_ok());
        assert!(rt.status().await.unwrap().identity_present);
        rt.shutdown().await;
        db.close().await;
    }

    #[tokio::test]
    async fn a_reset_of_the_lock_leaves_the_messenger_without_a_key_until_one_is_imported() {
        let dir = tempfile::tempdir().unwrap();
        // The data file as the shell opens it: the tables of the core and of the lock.
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        lock.set(Some("1357".into()), None, Some("pin".into()), None).await.unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone()))).await.unwrap();
        let created = rt.identity().create("backup words").await.unwrap();

        // A closed lock or a key in its place keeps the identity.
        lock.lock();
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_some());
        assert!(lock.unlock("1357").await.unwrap());
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_some());

        give_up_and_reset(&db, &lock).await;
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_none());
        assert!(!rt.status().await.unwrap().identity_present);

        let back = rt.identity().import_ncryptsec(&created.ncryptsec, "backup words").await.unwrap();
        assert_eq!(back.npub, created.identity.npub);
        assert!(rt.identity().load_keys().await.is_ok());

        // Demo data: the wipe leaves no key to look into yet, the lock set
        // after it opens the box without the messenger's key.
        lock.wipe().await.unwrap();
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_some());
        lock.set(Some("demo".into()), None, Some("password".into()), None).await.unwrap();
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_none());
        rt.shutdown().await;
        db.close().await;
    }

    /// A device whose vault took the row of another one, behind the PIN
    /// `2468`, while it was locked behind `1357`: the key of the account
    /// and its post-quantum secret stay under the replaced key, which
    /// waits. The lock is left closed.
    struct Stuck {
        db: sqlx::SqlitePool,
        lock: Arc<Lock>,
        rt: MessengerRuntime,
        created: CreatedIdentity,
        /// The bytes of the post-quantum secret the device made.
        made: Vec<u8>,
    }

    impl Stuck {
        /// The values of the identity in the box of the messenger.
        async fn stored(&self) -> i64 {
            sqlx::query_scalar("SELECT COUNT(*) FROM lock_secrets WHERE box = 'messenger' AND key LIKE 'identity.%'")
                .fetch_one(&self.db)
                .await
                .unwrap()
        }
    }

    async fn stuck(dir: &tempfile::TempDir) -> Stuck {
        // A data file as the shell opens it: the tables of the core and of the lock.
        let open = |name: &'static str| {
            let path = dir.path().join(name);
            async move {
                let lock_schema = veydan_core::Schema {
                    module: "lock",
                    steps: veydan_lock::SCHEMA_STEPS,
                };
                veydan_core::db::open(&path, &[veydan_core::SCHEMA, lock_schema])
                    .await
                    .unwrap()
            }
        };
        let db = open("a.db").await;
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        lock.set(Some("1357".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone())))
            .await
            .unwrap();
        rt.relays().set_silent(true).await.unwrap();
        let created = rt.identity().create("backup words").await.unwrap();
        let made = rt.identity().pq_create().await.unwrap();

        // The row of another device, behind its own PIN, takes the place
        // of this one's while the app is locked; the sync keeps the old wrap.
        let other = open("b.db").await;
        let b = Lock::new(other.clone());
        b.open_default().await.unwrap();
        b.set(Some("2468".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let theirs = veydan_lock::key_id(&other).await.unwrap().unwrap();
        other.close().await;
        lock.lock();
        lock.keep_replaced_key(Some(&theirs)).await.unwrap();
        let mut conn = db.acquire().await.unwrap();
        let b_path = dir.path().join("b.db").display().to_string();
        sqlx::query("ATTACH DATABASE ? AS b")
            .bind(b_path)
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("DELETE FROM main.password_vault")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("INSERT INTO main.password_vault SELECT * FROM b.password_vault")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("DETACH DATABASE b")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        lock.refresh_after_sync().await;
        let made = made.secret.to_bytes().to_vec();
        Stuck {
            db,
            lock,
            rt,
            created,
            made,
        }
    }

    /// Pq-plan §11, row 131 (b): a synced row behind another PIN took the
    /// place of the device's while it was locked, and the key of the
    /// account and its post-quantum secret stay under the replaced key,
    /// which waits for the PIN the device had. The removal of the identity
    /// would delete both without a key, unread: it is refused with
    /// `secrets_unread` and touches nothing. Once the earlier PIN has
    /// opened the key the values read, and the removal goes through.
    #[tokio::test]
    async fn the_identity_is_not_removed_while_its_secrets_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let s = stuck(&dir).await;
        let Stuck {
            lock,
            rt,
            created,
            made,
            ..
        } = &s;
        assert_eq!(s.stored().await, 2);

        // Behind the closed lock, and behind the open one whose replaced key waits.
        assert!(matches!(
            drop_identity(rt).await,
            Err(AppError::SecretsUnread)
        ));
        assert!(lock.unlock("2468").await.unwrap());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        assert!(secrets_unread(rt).await);
        assert!(matches!(
            drop_identity(rt).await,
            Err(AppError::SecretsUnread)
        ));
        forget_lost_identity(rt).await;
        assert_eq!(
            rt.identity().get().await.unwrap().unwrap().npub,
            created.identity.npub
        );
        assert_eq!(s.stored().await, 2, "nothing was deleted");

        // The PIN the device had opens the replaced key: the values read.
        assert_eq!(lock.open_replaced_keys("1357").await.unwrap(), 0);
        assert!(!secrets_unread(rt).await);
        assert_eq!(
            rt.identity()
                .pq()
                .await
                .unwrap()
                .unwrap()
                .secret
                .to_bytes()
                .to_vec(),
            *made
        );
        drop_identity(rt).await.unwrap();
        assert!(rt.identity().get().await.unwrap().is_none());
        assert_eq!(s.stored().await, 0);
        rt.shutdown().await;
        s.db.close().await;
    }

    /// Pq-plan §11, rows 108, 109: on the stuck device, open behind the
    /// PIN of the row that came, the reset of the post-quantum secret
    /// (`messenger_pq_reset`) cannot read the secret it would replace: it
    /// waits under the replaced key for the PIN this device had. The
    /// command answers the word `pq_reset_store_pin` — not `db`, which any
    /// failure of a disk is — and nothing is written: the PIN named, the
    /// secret the device made is the one there. Another failure of the
    /// store stays `db`.
    #[tokio::test]
    async fn a_reset_the_store_refuses_for_the_earlier_pin_is_told_by_its_word() {
        use messenger_runtime::pqaccount::{PqResetReason, RESET_WORD};
        let dir = tempfile::tempdir().unwrap();
        let s = stuck(&dir).await;
        let Stuck { lock, rt, made, .. } = &s;
        assert!(lock.unlock("2468").await.unwrap());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        let refused = rt
            .pq_reset_account_for(RESET_WORD, PqResetReason::Lost)
            .await
            .unwrap_err();
        assert!(
            matches!(&refused, MessengerError::Storage(_)),
            "{refused:?}"
        );
        assert!(
            matches!(map_err(refused.clone()), AppError::Db(_)),
            "the word is the reset's alone"
        );
        let told = serde_json::to_value(pq::reset_refusal(refused)).unwrap();
        assert_eq!(
            told,
            serde_json::json!({ "code": "other", "message": "pq_reset_store_pin" })
        );
        let disk = pq::reset_refusal(MessengerError::Storage("disk I/O error".into()));
        assert!(matches!(disk, AppError::Db(m) if m == "disk I/O error"));

        assert_eq!(lock.open_replaced_keys("1357").await.unwrap(), 0);
        let kept = rt.identity().pq().await.unwrap().unwrap();
        assert_eq!(
            kept.secret.to_bytes().to_vec(),
            *made,
            "nothing was written"
        );
        rt.shutdown().await;
        s.db.close().await;
    }

    /// A key backup under a wrong password, and a string that is no backup,
    /// reach the page as the codes `backup_wrong_password` and
    /// `backup_not_backup` from each command that opens one — the imports
    /// (`messenger_identity_import` with `ncryptsec`,
    /// `messenger_identity_import_backup`: `map_err`) and
    /// `messenger_pq_take_backup` (`pq::refusal`) — never as the English
    /// of the identity the page would have to match.
    #[tokio::test]
    async fn the_refusals_of_a_key_backup_reach_the_page_as_codes() {
        let dir = tempfile::tempdir().unwrap();
        let lock_schema = veydan_core::Schema {
            module: "lock",
            steps: veydan_lock::SCHEMA_STEPS,
        };
        let db = veydan_core::db::open(
            &dir.path().join(veydan_core::db::DB_FILE),
            &[veydan_core::SCHEMA, lock_schema],
        )
        .await
        .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone())))
            .await
            .unwrap();
        rt.relays().set_silent(true).await.unwrap();
        let created = rt.identity().create("the password").await.unwrap();
        let word = |e: AppError| serde_json::to_value(e).unwrap();
        let code = |c: &str| serde_json::json!({ "code": "other", "message": c });

        let wrong = rt
            .identity_import_backup(&created.ncryptsec, "another one")
            .await
            .unwrap_err();
        assert_eq!(word(map_err(wrong)), code("backup_wrong_password"));
        let wrong = rt
            .pq_take_backup(&created.ncryptsec, "another one")
            .await
            .unwrap_err();
        assert_eq!(word(pq::refusal(wrong)), code("backup_wrong_password"));
        let wrong = import_identity(&rt, "ncryptsec", &created.ncryptsec, "another one")
            .await
            .unwrap_err();
        assert_eq!(word(wrong), code("backup_wrong_password"));

        let none = rt
            .identity_import_backup(&created.identity.npub, "the password")
            .await
            .unwrap_err();
        assert_eq!(word(map_err(none)), code("backup_not_backup"));
        let none = rt
            .pq_take_backup("vbackup1qqqqqqqq", "the password")
            .await
            .unwrap_err();
        assert_eq!(word(pq::refusal(none)), code("backup_not_backup"));
        rt.shutdown().await;
        db.close().await;
    }

    /// The watcher of the lock removes an identity whose key is gone from
    /// the open box (`forget_lost_identity`). On the stuck device the key
    /// is gone while the post-quantum secret still waits under the
    /// replaced key: the removal would delete it unread, so the identity
    /// and the secret stay (pq-plan §11, row 131 (b); the test of the
    /// review, m1: before, the watcher returned at its first guard and the
    /// refusal was never asked).
    #[tokio::test]
    async fn the_watcher_keeps_an_identity_whose_key_is_gone_while_a_secret_of_it_waits() {
        let dir = tempfile::tempdir().unwrap();
        let s = stuck(&dir).await;
        let Stuck {
            lock,
            rt,
            created,
            made,
            ..
        } = &s;
        assert!(lock.unlock("2468").await.unwrap());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        lock.secret_box(SECRET_BOX)
            .delete("identity.nsec")
            .await
            .unwrap();
        assert!(matches!(
            rt.identity().load_keys().await,
            Err(MessengerError::SecretMissing(_))
        ));
        assert_eq!(
            s.stored().await,
            1,
            "the post-quantum secret alone, under the key that waits"
        );
        forget_lost_identity(rt).await;
        caught_up(rt).await;
        assert_eq!(
            rt.identity().get().await.unwrap().unwrap().npub,
            created.identity.npub
        );
        assert_eq!(s.stored().await, 1, "nothing was deleted");

        // The earlier PIN opens what waits: the secret reads, and only
        // then the identity whose key is gone goes.
        assert_eq!(lock.open_replaced_keys("1357").await.unwrap(), 0);
        assert_eq!(
            rt.identity()
                .pq()
                .await
                .unwrap()
                .unwrap()
                .secret
                .to_bytes()
                .to_vec(),
            *made
        );
        forget_lost_identity(rt).await;
        assert!(rt.identity().get().await.unwrap().is_none());
        assert_eq!(s.stored().await, 0);
        rt.shutdown().await;
        s.db.close().await;
    }

    /// The ways out of the stuck device that need no PIN nobody has
    /// (the review of pq/lock-rescue, B1). The person's own backup of the
    /// key, imported over the identity by the command of the import,
    /// writes the key again under the key the vault has open: the account
    /// goes on, its chats and the secret that waits are untouched; the key
    /// of another account stays refused. And the word of the person gives
    /// up what waits (`Lock::give_up_unread`): nothing is unread any more,
    /// and the removal of the identity goes through.
    #[tokio::test]
    async fn the_own_backup_writes_the_key_again_and_the_word_gives_up_what_waits() {
        let dir = tempfile::tempdir().unwrap();
        let s = stuck(&dir).await;
        let Stuck {
            lock, rt, created, ..
        } = &s;
        assert!(lock.unlock("2468").await.unwrap());
        assert!(matches!(
            rt.identity().load_keys().await,
            Err(MessengerError::Storage(_))
        ));
        messenger_store::chats::ensure_dm(rt.store(), "bb", None)
            .await
            .unwrap();
        let chats = || async {
            messenger_store::chats::list(rt.store(), true)
                .await
                .unwrap()
                .len()
        };

        // Another key, of any kind, is refused and changes nothing.
        let other = {
            use nostr::nips::nip19::ToBech32 as _;
            nostr::key::Keys::generate()
                .secret_key()
                .to_bech32()
                .unwrap()
        };
        assert!(import_identity(rt, "nsec", &other, "").await.is_err());
        assert!(
            import_identity(rt, "ncryptsec", &created.ncryptsec, "another password")
                .await
                .is_err()
        );
        assert!(matches!(
            rt.identity().load_keys().await,
            Err(MessengerError::Storage(_))
        ));

        // Its own backup: the key reads again, nothing else moved.
        let (back, _) = import_identity(rt, "ncryptsec", &created.ncryptsec, "backup words")
            .await
            .unwrap();
        assert_eq!(back.npub, created.identity.npub);
        assert_eq!(
            rt.identity()
                .load_keys()
                .await
                .unwrap()
                .public_key()
                .to_hex(),
            created.identity.pubkey.as_hex()
        );
        assert_eq!(chats().await, 1, "the chats of the account stay");
        assert_eq!(s.stored().await, 2);
        assert_eq!(
            lock.closed_keys().await.unwrap(),
            1,
            "the secret of the account still waits"
        );
        // A key that reads is not imported twice.
        assert!(
            import_identity(rt, "ncryptsec", &created.ncryptsec, "backup words")
                .await
                .is_err()
        );

        // The removal is still refused: the post-quantum secret waits.
        assert!(matches!(
            drop_identity(rt).await,
            Err(AppError::SecretsUnread)
        ));
        assert!(
            lock.give_up_unread("delete", Some("2468"), false).await.is_err(),
            "not the word"
        );
        lock.give_up_unread(veydan_lock::GIVE_UP_WORD, Some("2468"), false)
            .await
            .unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 0);
        assert_eq!(
            s.stored().await,
            1,
            "the key the vault reads stays, the secret nobody reads went"
        );
        assert!(rt.identity().load_keys().await.is_ok());
        assert!(!secrets_unread(rt).await);
        drop_identity(rt).await.unwrap();
        assert!(rt.identity().get().await.unwrap().is_none());
        assert_eq!(s.stored().await, 0);
        rt.shutdown().await;
        s.db.close().await;
    }

    /// The demo data wiped the lock and the messenger dropped its identity;
    /// its chats stayed. A new account made then starts with none of them
    /// (the iPhone of 2026-11-04 showed the old chats to the new key); the
    /// key of the old one imported again would have found them.
    #[tokio::test]
    async fn a_new_account_after_the_demo_data_sees_nothing_of_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(LockBox(lock.clone()))).await.unwrap();
        let old = rt.identity().create("backup words").await.unwrap();
        messenger_store::chats::ensure_dm(rt.store(), &"bb".repeat(32), None).await.unwrap();

        lock.wipe().await.unwrap();
        lock.set(Some("demo".into()), None, Some("password".into()), None).await.unwrap();
        forget_lost_identity(&rt).await;
        assert!(rt.identity().get().await.unwrap().is_none());
        assert_eq!(messenger_store::chats::list(rt.store(), true).await.unwrap().len(), 1, "kept for the same key");

        let new = rt.identity().create("other words").await.unwrap();
        assert_ne!(new.identity.npub, old.identity.npub);
        rt.refresh_signer().await.unwrap();
        assert!(messenger_store::chats::list(rt.store(), true).await.unwrap().is_empty());
        rt.shutdown().await;
        db.close().await;
    }

    /// A reset of the lock while the messenger is switched off reaches no
    /// watcher: the start that follows finds the key gone and drops the
    /// identity, as the watcher would have (platform-spec 12, 19 № 41). A
    /// closed box at the start keeps it.
    #[tokio::test]
    async fn a_reset_of_the_lock_while_the_messenger_is_off_reaches_it_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        lock.set(Some("1357".into()), None, Some("pin".into()), None).await.unwrap();
        let secrets: Arc<dyn SecretStore> = Arc::new(LockBox(lock.clone()));
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let slot = Slot::default();
        let start = || slot.start(MessengerRuntime::start(config.clone(), secrets.clone()), |_| Vec::new());

        start().await.unwrap();
        slot.runtime().unwrap().identity().create("backup words").await.unwrap();
        slot.stop(|_| async {}).await;

        // A closed box says nothing of the key.
        lock.lock();
        start().await.unwrap();
        let rt = slot.runtime().unwrap();
        assert!(rt.identity().get().await.unwrap().is_some());
        drop(rt);
        slot.stop(|_| async {}).await;

        assert!(lock.unlock("1357").await.unwrap());
        give_up_and_reset(&db, &lock).await;
        start().await.unwrap();
        let rt = slot.runtime().unwrap();
        assert!(rt.identity().get().await.unwrap().is_none());
        assert!(!rt.status().await.unwrap().identity_present);
        drop(rt);
        slot.stop(|_| async {}).await;
        db.close().await;
    }

    /// A relay that takes connections, completes the handshake, reads what
    /// the client sends and answers nothing, and counts the connections that
    /// are open.
    struct Relay {
        url: String,
        events: tokio::sync::mpsc::UnboundedReceiver<bool>,
        open: usize,
    }

    impl Relay {
        async fn start() -> Self {
            use futures_util::StreamExt;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://127.0.0.1:{}", listener.local_addr().unwrap().port());
            let (tx, events) = tokio::sync::mpsc::unbounded_channel();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let tx = tx.clone();
                    tokio::spawn(async move {
                        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
                        let _ = tx.send(true);
                        while let Some(Ok(_)) = ws.next().await {}
                        let _ = tx.send(false);
                    });
                }
            });
            Self { url, events, open: 0 }
        }

        /// Follows the connections until `done` holds of the number open, or
        /// `wait` runs out; whether it held.
        async fn until(&mut self, wait: Duration, done: impl Fn(usize) -> bool) -> bool {
            let deadline = tokio::time::Instant::now() + wait;
            while !done(self.open) {
                match tokio::time::timeout_at(deadline, self.events.recv()).await {
                    Ok(Some(opened)) => self.count(opened),
                    _ => return false,
                }
            }
            true
        }

        fn count(&mut self, opened: bool) {
            if opened {
                self.open += 1;
            } else {
                self.open -= 1;
            }
        }

        /// No connection opens for `wait`.
        async fn quiet(&mut self, wait: Duration) -> bool {
            let before = self.open;
            !self.until(wait, |open| open > before).await
        }

        /// The connections once nothing has changed for a second: a client
        /// that rebuilds its pool closes one and opens another.
        async fn settled(&mut self) -> usize {
            while let Ok(Some(opened)) = tokio::time::timeout(Duration::from_secs(1), self.events.recv()).await {
                self.count(opened);
            }
            self.open
        }
    }

    /// Switched off and on in one process (platform-spec 12, 19 № 29): the
    /// stop aborts every task that served the runtime and closes its relay
    /// connections even while a command still holds the runtime, nothing
    /// connects while it is off, the commands answer `messenger_stopped`, and
    /// a start over the same folder finds the identity and connects again.
    /// The relay is a local socket: the test needs no network.
    #[tokio::test]
    async fn the_messenger_stops_and_starts_again_in_one_process() {
        let dir = tempfile::tempdir().unwrap();
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        let secrets: Arc<dyn SecretStore> = Arc::new(LockBox(lock.clone()));
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let mut relay = Relay::start().await;
        let wait = Duration::from_secs(20);

        // A task like the watchers: it holds the runtime until it is aborted.
        let serve = |rt: &Arc<MessengerRuntime>| {
            let rt = rt.clone();
            vec![tauri::async_runtime::spawn(async move {
                loop {
                    let _ = rt.relays().list().await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })]
        };
        let slot = Slot::default();
        assert!(matches!(slot.runtime(), Err(AppError::Other(m)) if m == STOPPED));
        // Before the start the app makes after sync, a cycle waits with why.
        assert_eq!(slot.down(true).as_deref(), Some("the messenger is starting"));
        assert_eq!(slot.down(false).as_deref(), Some("the messenger is switched off"));
        slot.start(MessengerRuntime::start(config.clone(), secrets.clone()), serve).await.unwrap();
        assert_eq!(slot.down(true), None);
        let rt = slot.runtime().unwrap();
        rt.relays().add_user(&relay.url, None).await.unwrap();
        rt.servers_use_own().await.unwrap();
        let npub = rt.identity().create("pw").await.unwrap().identity.npub;
        // The session starts as at the app's first status call.
        tokio::time::timeout(wait, rt.refresh_signer()).await.unwrap().unwrap();
        assert!(relay.until(wait, |open| open > 0).await, "the session did not connect");
        assert!(relay.settled().await > 0);
        // A second start while it runs changes nothing.
        slot.start(async { Err(MessengerError::Invalid("not called".into())) }, serve).await.unwrap();
        assert!(Arc::ptr_eq(&rt, &slot.runtime().unwrap()));

        // A command under way holds the runtime through the stop.
        let held = Arc::downgrade(&rt);
        slot.stop(|rt| async move { assert!(rt.status().await.is_ok()) }).await;
        assert!(relay.until(Duration::from_secs(10), |open| open == 0).await, "a relay connection stays open");
        assert!(matches!(slot.runtime(), Err(AppError::Other(m)) if m == STOPPED));
        assert_eq!(slot.error(), None);
        drop(rt);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while held.upgrade().is_some() {
            assert!(tokio::time::Instant::now() < deadline, "a task still holds the runtime");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(relay.quiet(Duration::from_secs(3)).await, "something connected while the messenger was off");
        // A second stop does nothing.
        slot.stop(|_| async { panic!("nothing runs") }).await;

        slot.start(MessengerRuntime::start(config.clone(), secrets.clone()), serve).await.unwrap();
        let rt = slot.runtime().unwrap();
        assert_eq!(rt.identity().get().await.unwrap().map(|i| i.npub), Some(npub));
        tokio::time::timeout(wait, rt.refresh_signer()).await.unwrap().unwrap();
        assert!(relay.until(wait, |open| open > 0).await, "the session did not connect again");
        assert!(relay.settled().await > 0);
        drop(rt);
        slot.stop(|_| async {}).await;
        assert!(relay.until(Duration::from_secs(10), |open| open == 0).await);

        // A start that fails leaves the slot empty with the reason.
        let failed = slot.start(async { Err(MessengerError::Storage("broken".into())) }, serve).await;
        assert!(matches!(failed, Err(AppError::Other(_))));
        let reason = slot.error().unwrap();
        assert!(reason.contains("broken"), "{reason}");
        assert!(matches!(slot.runtime(), Err(AppError::Other(m)) if m == reason));
        assert!(slot.down(true).is_some_and(|why| why.starts_with("the messenger did not start") && why.contains("broken")));
        // Switched on by the user, it failed and the shell switched it back
        // off: the journal tells the failure, not a switch the user made.
        assert_eq!(slot.down(false), slot.down(true));
        db.close().await;
    }

    /// What the shell's `open_source` gives for a `content://` URI: a name
    /// from another app and a way to read the file.
    fn picked(name: &str, file: &Path) -> veydan_shell::FileSource {
        let file = file.to_owned();
        veydan_shell::FileSource {
            name: name.into(),
            len: None,
            open: Arc::new(move || std::fs::File::open(&file)),
        }
    }

    #[tokio::test]
    async fn a_picked_file_is_copied_into_the_folder_of_the_messenger_under_its_last_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("source.bin");
        std::fs::write(&file, b"the bytes of a picked file").unwrap();
        let data_dir = dir.path().join(DATA_SUBDIR);

        let copied = copy_picked(picked("Download/../photos/IMG_1.jpg", &file), &data_dir, 1 << 20).await.unwrap();
        assert_eq!(copied.file_name().unwrap(), "IMG_1.jpg");
        assert_eq!(copied.parent().unwrap().parent().unwrap(), data_dir.join("outgoing"));
        assert_eq!(std::fs::read(&copied).unwrap(), b"the bytes of a picked file");

        // A name that would hide the file or say nothing becomes `file`.
        for name in [".profile", "  ", "a\\b\\", "dir/"] {
            let copied = copy_picked(picked(name, &file), &data_dir, 1 << 20).await.unwrap();
            assert_eq!(copied.file_name().unwrap(), "file", "{name:?}");
        }
    }

    /// A file larger than may be sent is refused: before the copy when its
    /// source tells its size, else once the copy grows past the limit, and
    /// nothing of it stays.
    #[tokio::test]
    async fn a_picked_file_too_large_to_send_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("source.bin");
        std::fs::write(&file, [7u8; 100]).unwrap();
        let data_dir = dir.path().join(DATA_SUBDIR);
        // Told by the name its source gives, which a person reads.
        let too_large = |e: AppError| assert_eq!(e.to_string(), "err.file_too_large: big.bin");

        let told = veydan_shell::FileSource { len: Some(100), ..picked("big.bin", &file) };
        too_large(copy_picked(told, &data_dir, 99).await.unwrap_err());
        assert!(!data_dir.exists(), "nothing was copied");
        too_large(copy_picked(picked("big.bin", &file), &data_dir, 99).await.unwrap_err());
        let left = std::fs::read_dir(data_dir.join("outgoing")).unwrap().count();
        assert_eq!(left, 0, "the copy went");

        let copied = copy_picked(picked("fits.bin", &file), &data_dir, 100).await.unwrap();
        assert_eq!(std::fs::read(&copied).unwrap().len(), 100, "exactly the limit goes");
    }

    /// A shot of the camera leaves the cache only once its import went
    /// through: a copy that failed (here the read broke off) keeps it, and
    /// it may be picked again (ROO-144, return 1).
    #[tokio::test]
    async fn a_shot_of_the_camera_stays_when_its_copy_fails() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("attach-capture").join("shot.jpg");
        std::fs::create_dir_all(shot.parent().unwrap()).unwrap();
        std::fs::write(&shot, b"\xFF\xD8 the shot").unwrap();
        let data_dir = dir.path().join(DATA_SUBDIR);
        let forget = || async { std::fs::remove_file(&shot).unwrap() };

        let broken = veydan_shell::FileSource {
            name: "shot.jpg".into(),
            len: None,
            open: Arc::new(|| Err(std::io::Error::other("no room left"))),
        };
        let failed = then_forget(copy_picked(broken, &data_dir, 1 << 20).await, forget()).await;
        assert!(failed.is_err());
        assert!(shot.exists(), "the shot is kept");

        let copied = then_forget(copy_picked(picked("shot.jpg", &shot), &data_dir, 1 << 20).await, forget()).await.unwrap();
        assert!(!shot.exists(), "it goes once the copy is the app's own");
        assert_eq!(std::fs::read(&copied).unwrap(), b"\xFF\xD8 the shot");
    }

    /// The decoder of a phone in a test: a JPEG of its own, or a failure.
    struct Decoder {
        fail: bool,
    }

    #[async_trait]
    impl messenger_media::common::PictureConverter for Decoder {
        async fn to_jpeg(&self, _src: &Path, dst: &Path, _max_pixels: u64, _quality: u8) -> Result<(), String> {
            if self.fail {
                return Err("not readable".into());
            }
            std::fs::write(dst, b"\xFF\xD8\xFF\xE0 a jpeg").map_err(|e| e.to_string())
        }
    }

    /// The first bytes of a HEIC of an iPhone.
    fn heic_bytes() -> Vec<u8> {
        let mut b = 24u32.to_be_bytes().to_vec();
        b.extend_from_slice(b"ftypheic\0\0\0\0mif1heic");
        b.extend_from_slice(b"\0\0\0\x08meta");
        b
    }

    /// A store of secrets in memory: the runtime of a test without the lock.
    #[derive(Default)]
    struct Memory(std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>);

    #[async_trait]
    impl SecretStore for Memory {
        async fn get(&self, key: &str) -> messenger_core::Result<Option<Zeroizing<Vec<u8>>>> {
            Ok(self.0.lock().unwrap().get(key).cloned().map(Zeroizing::new))
        }
        async fn put(&self, key: &str, value: &[u8]) -> messenger_core::Result<()> {
            self.0.lock().unwrap().insert(key.into(), value.to_vec());
            Ok(())
        }
        async fn delete(&self, key: &str) -> messenger_core::Result<()> {
            self.0.lock().unwrap().remove(key);
            Ok(())
        }
        async fn is_unlocked(&self) -> bool {
            true
        }
    }

    /// A HEIC pasted from a phone's clipboard takes the common step of any
    /// import: a photo `.jpg` (`image/jpeg`, kind `image`) when the decoder
    /// reads it; one it cannot read stays as it was and goes as a file with
    /// its note; a computer (no decoder) leaves it a file, as before.
    #[tokio::test]
    async fn a_pasted_heic_takes_the_common_step() {
        let dir = tempfile::tempdir().unwrap();
        let config = MessengerConfig::new(dir.path().join(DATA_SUBDIR));
        let rt = MessengerRuntime::start(config, Arc::new(Memory::default())).await.unwrap();

        let (jpeg, note) = import_pasted(&rt, Some("IMG_7.heic"), &heic_bytes(), Some(&Decoder { fail: false })).await.unwrap();
        assert_eq!(note, None);
        let view = rt.picked(&jpeg).await.unwrap();
        assert_eq!((view.name.as_str(), view.mime.as_str(), view.kind.as_str()), ("IMG_7.jpg", "image/jpeg", "image"));
        assert_eq!(std::fs::read_dir(jpeg.parent().unwrap()).unwrap().count(), 1, "the HEIC copy went");

        let (kept, note) = import_pasted(&rt, Some("IMG_8.heic"), &heic_bytes(), Some(&Decoder { fail: true })).await.unwrap();
        assert_eq!(note, Some(NOTE_UNSUPPORTED));
        assert_eq!(std::fs::read(&kept).unwrap(), heic_bytes(), "it goes as it was");
        let view = rt.picked(&kept).await.unwrap();
        assert_eq!((view.name.as_str(), view.kind.as_str()), ("IMG_8.heic", "file"));

        let (desktop, note) = import_pasted(&rt, Some("IMG_9.heic"), &heic_bytes(), None).await.unwrap();
        assert_eq!(note, None);
        assert_eq!(desktop.file_name().unwrap(), "IMG_9.heic");
        rt.shutdown().await;
    }

    /// A path that is not `content://` is read only when the user picked it:
    /// the scope of fs let it in, or it is a copy in `outgoing/` (Android's
    /// import). Anything else — a file of the home folder, `outgoing/`
    /// itself, a way out of it by `..` or by a link — is refused.
    #[test]
    fn a_file_goes_out_only_from_a_path_the_user_picked() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join(DATA_SUBDIR);
        let outgoing = data_dir.join("outgoing");
        std::fs::create_dir_all(outgoing.join("5e")).unwrap();
        let copy = outgoing.join("5e").join("IMG_1.jpg");
        std::fs::write(&copy, b"a copy").unwrap();
        let secret = dir.path().join("id_ed25519");
        std::fs::write(&secret, b"a key").unwrap();
        let nothing = |_: &Path| false;

        assert!(picked_path(&copy, &data_dir, nothing));
        assert!(!picked_path(&secret, &data_dir, nothing));
        assert!(picked_path(&secret, &data_dir, |p| p == secret.as_path()), "the picker let it in");
        assert!(!picked_path(&outgoing, &data_dir, nothing));
        assert!(!picked_path(&outgoing.join("5e"), &data_dir, nothing), "a folder is no file");
        assert!(!picked_path(&outgoing.join("..").join("..").join("id_ed25519"), &data_dir, nothing));
        assert!(!picked_path(&outgoing.join("gone.jpg"), &data_dir, nothing));
        #[cfg(unix)]
        {
            let link = outgoing.join("5e").join("link.jpg");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(!picked_path(&link, &data_dir, nothing), "a link out of outgoing/");
        }
        // Without an `outgoing/` nothing of the folder counts.
        assert!(!picked_path(&copy, &dir.path().join("elsewhere"), nothing));
    }

    /// «Open» lets the system open only what its viewer shows; a shortcut, a
    /// script, a page, a package or a type the list does not know is revealed.
    #[test]
    fn open_runs_nothing_a_sender_named() {
        for name in [
            "a.jpg", "a.JPEG", "a.png", "a.gif", "a.webp", "a.bmp", "a.heic", "a.avif", "a.mp4", "a.mov", "a.webm",
            "a.mkv", "a.m4v", "a.mp3", "a.m4a", "a.aac", "a.ogg", "a.opus", "a.wav", "a.flac", "a.pdf", "a.txt",
            "dir.v2/clip.MP4",
        ] {
            assert!(opens_in_place(Path::new(name)), "{name} opens");
        }
        for name in [
            "x.webloc", "x.inetloc", "x.website", "x.scf", "x.settingcontent-ms", "x.library-ms", "x.search-ms",
            "x.msc", "x.application", "x.appref-ms", "x.msix", "x.appx", "x.diagcab", "x.xll", "x.mht", "x.mhtml",
            "x.xhtml", "x.terminal", "x.tool", "x.workflow", "x.exe", "x.lnk", "x.desktop", "x.url", "x.html",
            "x.svg", "x.js", "x.sh", "x.docm", "x.unknown", "noext", ".jpg", "x.jpg.exe", "x.pdf ",
        ] {
            assert!(!opens_in_place(Path::new(name)), "{name} is revealed");
        }
    }

    /// The commands of the chats ask the lock first: closed, they answer
    /// `VaultLocked`; open, or no lock set, or no lock in the app, they go on.
    #[tokio::test]
    async fn a_closed_lock_closes_the_commands_of_the_chats() {
        let dir = tempfile::tempdir().unwrap();
        let lock_schema = veydan_core::Schema { module: "lock", steps: veydan_lock::SCHEMA_STEPS };
        let db = veydan_core::db::open(&dir.path().join(veydan_core::db::DB_FILE), &[veydan_core::SCHEMA, lock_schema])
            .await
            .unwrap();
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(unlocked(None).await.is_ok());
        assert!(unlocked(Some(&lock)).await.is_ok(), "no lock set");
        lock.set(Some("1357".into()), None, Some("pin".into()), None).await.unwrap();
        assert!(unlocked(Some(&lock)).await.is_ok());
        lock.lock();
        assert!(matches!(unlocked(Some(&lock)).await, Err(AppError::VaultLocked)));
        assert!(lock.unlock("1357").await.unwrap());
        assert!(unlocked(Some(&lock)).await.is_ok());
        db.close().await;
    }

    #[test]
    fn a_backup_password_has_at_least_eight_characters() {
        assert!(backup_password("").is_err());
        assert!(backup_password("1234567").is_err());
        assert!(backup_password("12345678").is_ok());
        // Characters, not bytes: eight letters of Cyrillic are enough, four are not.
        assert!(backup_password("пароль12").is_ok());
        assert!(backup_password("пару").is_err());
    }
}
