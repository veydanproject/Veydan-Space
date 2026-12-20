// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Whether the project's servers are reached directly or through a bridge.
//!
//! The user chooses one of three:
//!
//! - **off**: directly. When that stops working and a bridge would work,
//!   the app says so and offers to switch;
//! - **on**: through a bridge, always;
//! - **auto**: directly while that works, through a bridge when it does not.
//!
//! Only the project's servers are ever reached through a bridge, and only
//! with the project's servers chosen: a hub carries nothing else.
//!
//! What "does not work" means is found by trying, not by guessing at the
//! kind of trouble: a few hundred kilobytes are pushed the direct way and
//! through a bridge (see [`decide`]). A way that passes small requests and
//! stalls on large ones is the common case, and only moving bytes shows it.
//!
//! The bytes are pushed to a registry, and a registry is not a relay: a way
//! that carries to the one and not to the others leaves the user without
//! messages. So the direct way counts as working only when a relay of the
//! manifest answers on it too, and a bridge counts as helping only when a
//! relay is reached through it: relays that are down for everybody send
//! nobody to the bridges.
//!
//! `auto` leaves a bridge with care: the direct way has to carry twice, and
//! a direct way that failed again soon after it was gone back to is not
//! trusted for a week.

use crate::relays::{RelayService, ServersMode};
use messenger_core::traits::SystemClock;
use messenger_core::{Clock, MessengerError, Result};
use messenger_store::{settings, Store};
use messenger_transport::manifest::ManifestSource;
use messenger_transport::Manifest;
use messenger_vlink::proto::list::{SignedBridges, SignedList};
use messenger_vlink::{probe, trust, BridgeRef, Client, Net, NetConfig, Target};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};
use ts_rs::TS;

/// The diagnosis of the network, for a report of a bug (`crate::bug`).
mod diagnose;
pub use diagnose::{
    BridgeCheck, CallNodeCheck, CanaryCheck, DiagnosisServers, DirectCheck, HostKind, NetDiagnosis,
    DEADLINE as DIAGNOSIS_DEADLINE, DIAGNOSIS_VERSION, MAX_BRIDGES as DIAGNOSIS_MAX_BRIDGES,
    MAX_CALL_NODES as DIAGNOSIS_MAX_CALL_NODES,
};

pub const KEY_MODE: &str = "net.mode";
/// The last list the registry gave, as it came: signed, checked again
/// every time it is read.
const KEY_LIST: &str = "net.list";
const KEY_LIST_CHECKED: &str = "net.list.checked_at";
/// Bridges the user added, as references.
const KEY_PRIVATE: &str = "net.private";
/// The bridge that carried last: tried first next time.
const KEY_LAST_GOOD: &str = "net.last_good";
/// In `auto`: until when the bridge is used before the direct way is
/// tried again.
const KEY_AUTO_UNTIL: &str = "net.auto_until";
/// In `off`: a bridge would help, and the user has not answered yet.
const KEY_OFFER: &str = "net.offer";
const KEY_OFFER_DISMISSED: &str = "net.offer.dismissed_at";
const KEY_CHECKED: &str = "net.checked_at";
/// How long after the last check the next one may be made, seconds: short
/// after a check that found no way at all, see [`pause_after`].
const KEY_CHECK_PAUSE: &str = "net.check_pause";
/// In `auto`: when the bridge was last left for the direct way.
const KEY_AUTO_RELEASED: &str = "net.auto_released_at";

/// What a check moves each way: past the size at which a throttled way stalls.
const CHECK_BYTES: usize = 256 * 1024;
const DIRECT_PATIENCE: Duration = Duration::from_secs(8);
const BRIDGE_PATIENCE: Duration = Duration::from_secs(15);
/// A list older than this is asked for again when the app starts.
const LIST_REFRESH_SECS: i64 = 6 * 60 * 60;
/// `auto` goes back to trying the direct way after this long.
const AUTO_HOLD_SECS: i64 = 24 * 60 * 60;
/// The direct way failed again this soon after `auto` went back to it: it
/// comes and goes, and the bridge is held for [`AUTO_HOLD_LONG_SECS`].
const AUTO_RELAPSE_SECS: i64 = 6 * 60 * 60;
const AUTO_HOLD_LONG_SECS: i64 = 7 * 24 * 60 * 60;
/// Before a bridge is left the direct way is tried twice, this far apart.
const LEAVE_PAUSE: Duration = Duration::from_secs(3);
/// A check that found no way at all is made again after this long, then
/// after twice as long, up to [`CHECK_EVERY_SECS`]: a network that was only
/// coming up is not left alone for ten minutes.
const CHECK_AGAIN_SECS: i64 = 60;
/// How long the relays are given to answer, all asked at once.
const RELAY_PATIENCE: Duration = Duration::from_secs(6);
/// "Not now" is respected for this long.
const OFFER_QUIET_SECS: i64 = 7 * 24 * 60 * 60;
/// Checks cost bytes; signs of trouble come in bursts.
const CHECK_EVERY_SECS: i64 = 10 * 60;
/// With nothing wrong in sight the direct way is still tried once a day: a
/// way that passes small requests and stalls on large ones shows no sign
/// until a file is sent.
const CHECK_QUIET_SECS: i64 = 24 * 60 * 60;
/// No relay connected for this long, with a session running, is trouble.
const RELAYS_PATIENCE: Duration = Duration::from_secs(20);
/// A sleep of the beat took this much longer by the wall clock: the device
/// slept, or the system froze the app. The time a beat itself takes is not
/// counted (`beating`): a slow beat on a busy app is no sleep.
const WAKE_GAP: Duration = Duration::from_secs(10);
/// How long a connection that slept has to answer a ping.
const REVIVE_PATIENCE: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NetMode {
    Off,
    On,
    Auto,
}

impl NetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// A bridge the user added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BridgeView {
    pub id: String,
    pub addr: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
pub struct NetStatus {
    pub mode: NetMode,
    /// The project's servers are reached through a bridge right now.
    pub active: bool,
    /// The address of the bridge in use, while a connection to one is up.
    pub bridge: Option<String>,
    /// Bridges known: added, listed, built in.
    pub bridges: u32,
    pub private: Vec<BridgeView>,
    /// When the registry was last asked, unix seconds.
    #[ts(type = "number | null")]
    pub list_checked_at: Option<i64>,
    /// A bridge would help and the user has not answered: show the offer.
    pub offer: bool,
    /// False with the user's own servers chosen: bridges carry only the
    /// project's servers.
    pub available: bool,
}

/// What a check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct NetCheck {
    pub direct: bool,
    pub bridge: bool,
    pub verdict: Verdict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The direct way carries bytes.
    Direct,
    /// The direct way does not, a bridge does.
    Restricted,
    /// Neither does: there is no network, or no bridge that works.
    Offline,
}

pub fn decide(direct: bool, bridge: bool) -> Verdict {
    match (direct, bridge) {
        (true, _) => Verdict::Direct,
        (false, true) => Verdict::Restricted,
        (false, false) => Verdict::Offline,
    }
}

/// What to do about a verdict, given the mode. Kept apart from the doing
/// so that it can be tested without a network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// `off`: tell the user a bridge would help.
    Offer,
    /// `auto`: use the bridge until `until`.
    Hold {
        until: i64,
    },
    /// `auto`: the direct way works again.
    Release,
    /// `off`: the trouble is gone, the offer with it.
    Withdraw,
}

pub fn step(
    mode: NetMode,
    verdict: Verdict,
    now: i64,
    dismissed_at: Option<i64>,
    released_at: Option<i64>,
) -> Step {
    match (mode, verdict) {
        (NetMode::On, _) => Step::Nothing,
        (NetMode::Off, Verdict::Restricted) => match dismissed_at {
            Some(at) if now - at < OFFER_QUIET_SECS => Step::Nothing,
            _ => Step::Offer,
        },
        (NetMode::Off, Verdict::Direct) => Step::Withdraw,
        (NetMode::Auto, Verdict::Restricted) => Step::Hold {
            until: now + hold_secs(now, released_at),
        },
        (NetMode::Auto, Verdict::Direct) => Step::Release,
        // No network at all says nothing about which way is better.
        (_, Verdict::Offline) => Step::Nothing,
    }
}

/// How long `auto` holds the bridge: a day, or a week when the direct way
/// was gone back to (`released_at`) a few hours ago and failed again.
pub fn hold_secs(now: i64, released_at: Option<i64>) -> i64 {
    match released_at {
        Some(at) if (0..AUTO_RELAPSE_SECS).contains(&(now - at)) => AUTO_HOLD_LONG_SECS,
        _ => AUTO_HOLD_SECS,
    }
}

/// How long after a check the next one waits, given what it found and the
/// pause before it: a check that found no way is repeated in a minute, then
/// in two, four, eight, ten; any other waits the ten minutes.
pub fn pause_after(verdict: Verdict, before: Option<i64>) -> i64 {
    match (verdict, before) {
        (Verdict::Offline, Some(p)) if p < CHECK_EVERY_SECS => {
            (p * 2).clamp(CHECK_AGAIN_SECS, CHECK_EVERY_SECS)
        }
        (Verdict::Offline, None) => CHECK_AGAIN_SECS,
        _ => CHECK_EVERY_SECS,
    }
}

/// The relays of `manifest` as a bridge is asked for them: host and port.
fn relay_targets(manifest: &Manifest) -> Vec<Target> {
    manifest
        .relays
        .iter()
        .filter_map(|r| {
            let url = reqwest::Url::parse(r.url.trim()).ok()?;
            let port = match url.scheme() {
                "wss" | "https" => url.port().unwrap_or(443),
                "ws" | "http" => url.port().unwrap_or(80),
                _ => return None,
            };
            Target::new(url.host_str()?, port).ok()
        })
        .collect()
}

/// True as soon as one of `asked` says true; the rest are dropped.
async fn any_of(mut asked: tokio::task::JoinSet<bool>) -> bool {
    while let Some(done) = asked.join_next().await {
        if matches!(done, Ok(true)) {
            return true;
        }
    }
    false
}

/// The host of `wss://host…` or `https://host…`, as the clients read it
/// when they ask `Net::route` (`Url::host_str`): an IPv6 address in its
/// brackets, without what goes before an `@`.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url.trim()).ok()?;
    let host = url.host_str()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The servers of the project: everything the manifest names, the
/// registries of bridges among them (which stand behind servers of the
/// manifest, but need not).
pub fn project_hosts(manifest: &Manifest) -> BTreeSet<String> {
    let sources = manifest.sources.iter().filter_map(|s| match s {
        ManifestSource::Http { url, .. } => Some(url.as_str()),
        ManifestSource::Nostr { .. } => None,
    });
    manifest
        .relays
        .iter()
        .map(|r| r.url.as_str())
        .chain(manifest.media.iter().map(|m| m.url.as_str()))
        .chain(manifest.push.iter().map(|p| p.url.as_str()))
        .chain(sources)
        .chain(manifest.registries.iter().map(String::as_str))
        .filter_map(host_of)
        .collect()
}

/// Asked of a registry when the manifest names none.
fn no_registry() -> MessengerError {
    MessengerError::Transport("no registry is known".into())
}

fn now() -> i64 {
    SystemClock.now().secs()
}

fn transport(e: impl std::fmt::Display) -> MessengerError {
    MessengerError::Transport(e.to_string())
}

pub struct NetService {
    store: Store,
    net: Net,
    /// Since when no relay has been connected, while one should be.
    relays_down_since: std::sync::Mutex<Option<Instant>>,
    /// How many times a registry or a bridge was asked. Kept for the tests
    /// that say nothing is asked with the user's own servers.
    asked: std::sync::atomic::AtomicUsize,
    /// The pool's calls for a catch-up seen by the beat (`resync_is_due`),
    /// with the pool they are of: a pool made anew starts over.
    resync_seen: std::sync::Mutex<Option<(usize, tokio::sync::watch::Receiver<u64>)>>,
}

impl NetService {
    /// Puts in force what the app was using when it last ran, before any
    /// connection is made. [`NetService::apply`] then brings it up to date.
    pub async fn init(store: Store) -> Result<Self> {
        let net = Net::global().clone();
        // A door that did not open fails what goes through a bridge, and
        // nothing else: the messenger starts all the same.
        if let Err(e) = net
            .configure(messenger_notify::net::saved(&store).await?)
            .await
        {
            eprintln!("messenger net: {e}");
        }
        Ok(Self {
            store,
            net,
            relays_down_since: std::sync::Mutex::new(None),
            asked: std::sync::atomic::AtomicUsize::new(0),
            resync_seen: std::sync::Mutex::new(None),
        })
    }

    /// Whether the session ran its catch-ups again since the last look
    /// (`RelayPool::resync_due`). The first look at a pool sees nothing.
    fn resync_is_due(&self, pool: &std::sync::Arc<messenger_transport::RelayPool>) -> bool {
        let key = std::sync::Arc::as_ptr(pool) as usize;
        let mut seen = self.resync_seen.lock().unwrap_or_else(|p| p.into_inner());
        match seen.as_mut() {
            Some((of, due)) if *of == key => {
                let changed = due.has_changed().unwrap_or(false);
                if changed {
                    due.borrow_and_update();
                }
                changed
            }
            _ => {
                *seen = Some((key, pool.resync_due()));
                false
            }
        }
    }

    /// The runtime stops: the door of the bridges closes with it, so a
    /// messenger that is off holds no listening port and no bridge.
    pub fn shutdown(&self) {
        self.net.close();
    }

    pub async fn mode(&self) -> Result<NetMode> {
        Ok(settings::get(&self.store, KEY_MODE)
            .await?
            .as_deref()
            .and_then(NetMode::parse)
            .unwrap_or(NetMode::Auto))
    }

    async fn stamp(&self, key: &str) -> Result<Option<i64>> {
        Ok(settings::get(&self.store, key)
            .await?
            .and_then(|s| s.parse().ok()))
    }

    async fn private(&self) -> Result<Vec<BridgeRef>> {
        let text = settings::get(&self.store, KEY_PRIVATE)
            .await?
            .unwrap_or_else(|| "[]".into());
        let refs: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
        Ok(refs.iter().filter_map(|r| r.parse().ok()).collect())
    }

    async fn set_private(&self, bridges: &[BridgeRef]) -> Result<()> {
        let refs: Vec<String> = bridges.iter().map(BridgeRef::to_string).collect();
        settings::set(&self.store, KEY_PRIVATE, &serde_json::to_string(&refs)?).await
    }

    /// The bridges of the last list, when its signatures still hold.
    async fn listed(&self) -> Result<Vec<BridgeRef>> {
        let Some(text) = settings::get(&self.store, KEY_LIST).await? else {
            return Ok(Vec::new());
        };
        let Ok(signed) = serde_json::from_str::<SignedList>(&text) else {
            return Ok(Vec::new());
        };
        Ok(signed
            .verify(trust::ROOT_PUB, now().max(0) as u64)
            .map(|l| l.bridges)
            .unwrap_or_default())
    }

    /// Every bridge known, the ones to try first at the front: the one
    /// that carried last, the user's own, the registry's, the manifest's
    /// (`bridges` of `manifest`: where a client starts before any list was
    /// fetched; none is built into the app).
    pub async fn bridges(&self, manifest: &Manifest) -> Result<Vec<BridgeRef>> {
        let last_good: Option<BridgeRef> = settings::get(&self.store, KEY_LAST_GOOD)
            .await?
            .and_then(|r| r.parse().ok());
        let mut known: Vec<BridgeRef> = self.private().await?;
        known.extend(self.listed().await?);
        known.extend(manifest.bridge_refs());
        let mut out: Vec<BridgeRef> = Vec::new();
        // The last good one leads only while it is still among the known:
        // a bridge that left the list is not held on to.
        let first = last_good.filter(|b| known.contains(b));
        for bridge in first.into_iter().chain(known) {
            if !out.contains(&bridge) {
                out.push(bridge);
            }
        }
        Ok(out)
    }

    /// Works out what is in force now and puts it there. Returns whether
    /// the way of the project's servers changed, so that connections made
    /// the old way can be made anew.
    pub async fn apply(&self, relays: &RelayService) -> Result<bool> {
        let was = self.net.is_active();
        let (manifest, _) = relays.current_manifest().await?;
        let hosts = match relays.servers_mode().await? {
            Some(ServersMode::Veydan) => project_hosts(&manifest),
            _ => BTreeSet::new(),
        };
        let wanted = match self.mode().await? {
            NetMode::On => true,
            NetMode::Off => false,
            NetMode::Auto => self
                .stamp(KEY_AUTO_UNTIL)
                .await?
                .is_some_and(|until| now() < until),
        };
        let config = NetConfig {
            active: wanted && !hosts.is_empty(),
            hosts,
            bridges: self.bridges(&manifest).await?,
        };
        messenger_notify::net::save(&self.store, &config).await?;
        self.net.configure(config).await?;
        Ok(self.net.is_active() != was)
    }

    pub async fn set_mode(&self, mode: NetMode) -> Result<()> {
        settings::set(&self.store, KEY_MODE, mode.as_str()).await?;
        // The choice answers the offer, whatever the choice is.
        settings::delete(&self.store, KEY_OFFER).await?;
        if mode != NetMode::Auto {
            settings::delete(&self.store, KEY_AUTO_UNTIL).await?;
            settings::delete(&self.store, KEY_AUTO_RELEASED).await?;
        }
        Ok(())
    }

    pub async fn status(&self, relays: &RelayService) -> Result<NetStatus> {
        let private = self.private().await?;
        let (manifest, _) = relays.current_manifest().await?;
        Ok(NetStatus {
            mode: self.mode().await?,
            active: self.net.is_active(),
            bridge: self.net.current().await.map(|b| b.addr.to_string()),
            bridges: self.bridges(&manifest).await?.len() as u32,
            private: private
                .iter()
                .map(|b| BridgeView {
                    id: b.id.to_string(),
                    addr: b.addr.to_string(),
                })
                .collect(),
            list_checked_at: self.stamp(KEY_LIST_CHECKED).await?,
            offer: settings::get_bool(&self.store, KEY_OFFER, false).await?,
            available: relays.servers_mode().await? == Some(ServersMode::Veydan),
        })
    }

    /// Adds a bridge the user was given: its link (`veydan://vlink/…`), or
    /// the reference its own tools print (`address:port#id`).
    pub async fn add_bridge(&self, text: &str) -> Result<()> {
        let bridge = bridge_of(text).map_err(|code| MessengerError::Invalid(code.into()))?;
        let mut private = self.private().await?;
        if !private.contains(&bridge) {
            private.insert(0, bridge);
            self.set_private(&private).await?;
        }
        Ok(())
    }

    pub async fn remove_bridge(&self, id: &str) -> Result<()> {
        let mut private = self.private().await?;
        private.retain(|b| b.id.to_string() != id);
        self.set_private(&private).await
    }

    /// Asks a registry `manifest` names for bridges and keeps the answer
    /// when its signatures hold. Returns how many bridges it named. With
    /// no registry named, nothing is asked: a list kept from before is used
    /// while its signatures hold (the root's key is built in).
    pub async fn refresh_list(&self, manifest: &Manifest) -> Result<usize> {
        self.count_asked();
        let client = messenger_http::client(Duration::from_secs(6), Duration::from_secs(12))?;
        let mut last = no_registry();
        for registry in &manifest.registries {
            let asked = async {
                let response = client
                    .get(format!("{registry}/v1/list"))
                    .send()
                    .await
                    .map_err(transport)?;
                if !response.status().is_success() {
                    return Err(MessengerError::Transport(format!(
                        "the registry answered {}",
                        response.status()
                    )));
                }
                let text = response.text().await.map_err(transport)?;
                let signed: SignedList = serde_json::from_str(&text)?;
                let list = signed
                    .verify(trust::ROOT_PUB, now().max(0) as u64)
                    .map_err(|e| MessengerError::Invalid(format!("the list of bridges: {e}")))?;
                Ok((text, list.bridges.len()))
            };
            match asked.await {
                Ok((text, count)) => {
                    settings::set(&self.store, KEY_LIST, &text).await?;
                    settings::set(&self.store, KEY_LIST_CHECKED, &now().to_string()).await?;
                    return Ok(count);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// How many times a registry or a bridge was asked since the start.
    #[cfg(test)]
    pub(crate) fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn count_asked(&self) {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether the list is due: never asked, or asked long ago.
    pub async fn list_is_stale(&self) -> Result<bool> {
        Ok(self
            .stamp(KEY_LIST_CHECKED)
            .await?
            .is_none_or(|at| now() - at >= LIST_REFRESH_SECS))
    }

    /// Whether the direct way works, whatever the rule says: a relay of
    /// `manifest` answers on it, and it carries bytes to a registry. The
    /// relays are asked first: they cost nothing, and with none answering
    /// no bytes are pushed.
    async fn direct_works(&self, manifest: &Manifest) -> bool {
        self.relays_answer_direct(manifest).await && self.direct_carries(&manifest.registries).await
    }

    /// Whether a relay of `manifest` gives any HTTP answer the direct way.
    /// A manifest that names no relay has nothing to ask: true.
    async fn relays_answer_direct(&self, manifest: &Manifest) -> bool {
        let roots: Vec<String> = manifest
            .relays
            .iter()
            .filter_map(|r| diagnose::root_of(&r.url))
            .collect();
        if roots.is_empty() {
            return true;
        }
        self.count_asked();
        let Ok(builder) =
            messenger_http::builder_on(Net::new(), Duration::from_secs(5), RELAY_PATIENCE)
        else {
            return false;
        };
        let Ok(client) = builder.redirect(reqwest::redirect::Policy::none()).build() else {
            return false;
        };
        let mut asked = tokio::task::JoinSet::new();
        for root in roots {
            let client = client.clone();
            asked.spawn(async move { client.get(root).send().await.is_ok() });
        }
        any_of(asked).await
    }

    /// Whether the hub reaches a relay of `manifest` for a stream opened
    /// through a bridge. A manifest that names no relay: true.
    async fn relays_answer_by_bridge(&self, manifest: &Manifest, client: &Client) -> bool {
        let targets = relay_targets(manifest);
        if targets.is_empty() {
            return true;
        }
        let mut asked = tokio::task::JoinSet::new();
        for target in targets {
            let client = client.clone();
            asked.spawn(async move {
                matches!(
                    tokio::time::timeout(RELAY_PATIENCE, client.open(&target)).await,
                    Ok(Ok(_))
                )
            });
        }
        any_of(asked).await
    }

    /// Pushes bytes the direct way to a registry `registries` names,
    /// whatever the rule says: a client of its own, bound to a rule that
    /// sends nothing to a bridge.
    async fn direct_carries(&self, registries: &[String]) -> bool {
        self.count_asked();
        let Ok(builder) =
            messenger_http::builder_on(Net::new(), Duration::from_secs(5), DIRECT_PATIENCE)
        else {
            return false;
        };
        let Ok(client) = builder.build() else {
            return false;
        };
        for registry in registries {
            let sent = client
                .post(format!("{registry}/v1/canary"))
                .body(vec![0x5au8; CHECK_BYTES])
                .send()
                .await;
            if sent.is_ok_and(|r| r.status().is_success()) {
                return true;
            }
        }
        false
    }

    /// Whether a bridge, in use or not, helps: a relay of `manifest` is
    /// reached through it (asked first: with the relays down for everybody
    /// no bytes are pushed and nobody is sent to a bridge), and it carries
    /// bytes. The bridge that carried is remembered.
    async fn bridge_carries(&self, manifest: &Manifest) -> Result<bool> {
        self.count_asked();
        let Some(client) = self.net.client() else {
            return Ok(false);
        };
        if !self.relays_answer_by_bridge(manifest, &client).await {
            return Ok(false);
        }
        let carried =
            tokio::time::timeout(BRIDGE_PATIENCE, probe::run(&client, CHECK_BYTES as u64)).await;
        if !matches!(carried, Ok(Ok(_))) {
            return Ok(false);
        }
        if let Some(bridge) = client.current().await {
            settings::set(&self.store, KEY_LAST_GOOD, &bridge.to_string()).await?;
        }
        Ok(true)
    }

    /// Tries both ways and acts on what was found, as the mode says. The
    /// direct way is tried on the registries `manifest` names: with none,
    /// there is nothing to measure it on, and nothing is decided.
    pub async fn check(&self, manifest: &Manifest) -> Result<NetCheck> {
        settings::set(&self.store, KEY_CHECKED, &now().to_string()).await?;
        if manifest.registries.is_empty() {
            return Err(no_registry());
        }
        let mode = self.mode().await?;
        let held_until = self.stamp(KEY_AUTO_UNTIL).await?;
        let mut direct = self.direct_works(manifest).await;
        // The bridge is asked only when it matters.
        let bridge = if direct {
            false
        } else {
            self.bridge_carries(manifest).await?
        };
        if bridge {
            // The direct way is asked again before it is called restricted:
            // a network that was only coming up (a phone that just woke)
            // fails the first try and carries by the time a bridge did.
            direct = self.direct_works(manifest).await;
        } else if direct && mode == NetMode::Auto && held_until.is_some() {
            // A bridge is about to be left: the direct way carries twice,
            // or the bridge stays.
            tokio::time::sleep(LEAVE_PAUSE).await;
            direct = self.direct_works(manifest).await;
        }
        let verdict = decide(direct, bridge);
        eprintln!("messenger net: check: direct {direct}, bridge {bridge}");
        let pause = pause_after(verdict, self.stamp(KEY_CHECK_PAUSE).await?);
        settings::set(&self.store, KEY_CHECK_PAUSE, &pause.to_string()).await?;
        match step(
            mode,
            verdict,
            now(),
            self.stamp(KEY_OFFER_DISMISSED).await?,
            self.stamp(KEY_AUTO_RELEASED).await?,
        ) {
            Step::Nothing => {}
            Step::Offer => settings::set_bool(&self.store, KEY_OFFER, true).await?,
            Step::Withdraw => settings::delete(&self.store, KEY_OFFER).await?,
            Step::Hold { until } => {
                // A hold is never made shorter by a later check.
                let until = until.max(held_until.unwrap_or(0));
                settings::set(&self.store, KEY_AUTO_UNTIL, &until.to_string()).await?
            }
            Step::Release => {
                if held_until.is_some() {
                    settings::set(&self.store, KEY_AUTO_RELEASED, &now().to_string()).await?;
                }
                settings::delete(&self.store, KEY_AUTO_UNTIL).await?
            }
        }
        Ok(NetCheck {
            direct,
            bridge,
            verdict,
        })
    }

    /// A sign of trouble was seen. Says whether a check is worth it now:
    /// not with bridges always on, and not more often than every ten
    /// minutes; sooner after a check that found no way at all
    /// ([`pause_after`]).
    pub async fn check_is_due(&self) -> Result<bool> {
        if self.mode().await? == NetMode::On {
            return Ok(false);
        }
        let pause = self
            .stamp(KEY_CHECK_PAUSE)
            .await?
            .map_or(CHECK_EVERY_SECS, |p| p.clamp(CHECK_AGAIN_SECS, CHECK_EVERY_SECS));
        Ok(self
            .stamp(KEY_CHECKED)
            .await?
            .is_none_or(|at| now() - at >= pause))
    }

    /// Told every few seconds whether the relays are down while they should
    /// be up. Says true once, when that has lasted long enough to be trouble.
    pub fn relays_stuck(&self, down: bool) -> bool {
        let mut since = self.relays_down_since.lock().expect("relays_down_since");
        match (down, *since) {
            (false, _) => {
                *since = None;
                false
            }
            (true, None) => {
                *since = Some(Instant::now());
                false
            }
            (true, Some(at)) if at.elapsed() >= RELAYS_PATIENCE => {
                // Counted from now again: trouble that stays is reported
                // anew, and the pause between checks holds it back.
                *since = Some(Instant::now());
                true
            }
            (true, Some(_)) => false,
        }
    }

    /// With bridges not always on: was the direct way last tried long ago?
    /// While the offer is up, ten minutes is long: an offer made in a bad
    /// moment goes away by itself once the direct way carries again.
    pub async fn quiet_check_is_due(&self) -> Result<bool> {
        if self.mode().await? == NetMode::On {
            return Ok(false);
        }
        let every = if settings::get_bool(&self.store, KEY_OFFER, false).await? {
            CHECK_EVERY_SECS
        } else {
            CHECK_QUIET_SECS
        };
        Ok(self
            .stamp(KEY_CHECKED)
            .await?
            .is_none_or(|at| now() - at >= every))
    }

    /// Told every couple of seconds that the app runs, with how long the
    /// sleep of `beat` before it took by the wall clock (`beating`). Returns
    /// that, when it was long enough to have slept.
    pub fn beat(&self, beat: Duration, slept: Duration) -> Option<Duration> {
        (slept >= beat + WAKE_GAP).then_some(slept)
    }

    /// The device woke: relays down meanwhile were not trouble of the way,
    /// and their patience starts over.
    pub fn woke(&self) {
        *self.relays_down_since.lock().expect("relays_down_since") = None;
    }

    /// In `auto`, with the bridge in use: is it time to try the direct way?
    pub async fn hold_is_over(&self) -> Result<bool> {
        Ok(self.mode().await? == NetMode::Auto
            && self
                .stamp(KEY_AUTO_UNTIL)
                .await?
                .is_some_and(|until| now() >= until))
    }

    pub async fn dismiss_offer(&self) -> Result<()> {
        settings::delete(&self.store, KEY_OFFER).await?;
        settings::set(&self.store, KEY_OFFER_DISMISSED, &now().to_string()).await
    }
}

/// Calls `on_beat` with how long the sleep before it took by `wall`
/// (nothing before the first), then sleeps `beat`, for ever: what
/// `MessengerRuntime::net_beating` runs, with the clock and the sleep of
/// the tests here.
async fn beating<W, S, SF, B, BF>(beat: Duration, wall: W, mut sleep: S, mut on_beat: B)
where
    W: Fn() -> std::time::SystemTime,
    S: FnMut(Duration) -> SF,
    SF: std::future::Future<Output = ()>,
    B: FnMut(Duration) -> BF,
    BF: std::future::Future<Output = ()>,
{
    let mut slept = Duration::ZERO;
    loop {
        on_beat(slept).await;
        let before = wall();
        sleep(beat).await;
        // A clock set back gives no wake.
        slept = wall().duration_since(before).unwrap_or_default();
    }
}

// ─── The runtime's side ──────────────────────────────────────────────────────

use crate::MessengerRuntime;
use messenger_core::traits::UiEvent;

impl MessengerRuntime {
    pub async fn net_status(&self) -> Result<NetStatus> {
        self.net.status(&self.relays).await
    }

    /// Puts the choice, the manifest and the bridges known in force. When
    /// the way of the project's servers changed, the relays are connected
    /// anew: a connection made the old way would stay on it.
    pub async fn net_apply(&self) -> Result<()> {
        if self.net.apply(&self.relays).await? {
            self.relays.pool().await.reopen();
        }
        let _ = self.ui.send(UiEvent {
            name: "net".into(),
            payload: serde_json::json!({}),
        });
        Ok(())
    }

    /// Bridges carry only the project's servers: with the user's own chosen,
    /// or none chosen yet, no registry and no bridge is asked, whatever the
    /// entry (a check, a trouble, a change of mode). The checks of the
    /// entries below stand on this one.
    async fn net_is_available(&self) -> Result<bool> {
        Ok(self.relays.servers_mode().await? == Some(ServersMode::Veydan))
    }

    pub async fn net_set_mode(&self, mode: NetMode) -> Result<NetStatus> {
        self.net.set_mode(mode).await?;
        if !self.net_is_available().await? {
            // The choice is kept for the day the project's servers are used;
            // nothing is asked now.
            self.net_apply().await?;
            return self.net_status().await;
        }
        // The registries of the manifest in use: none is built in.
        let (manifest, _) = self.relays.current_manifest().await?;
        if mode != NetMode::Off {
            // Fresh bridges are worth a moment; the ones known do otherwise.
            if let Err(e) = self.net.refresh_list(&manifest).await {
                eprintln!("messenger net: the list of bridges was not refreshed: {e}");
            }
        }
        self.net_apply().await?;
        if mode != NetMode::Off && self.net_status().await?.active {
            // Through the bridge now: a newer list may be had this way even
            // when the direct way gave none.
            if self.net.list_is_stale().await? && self.net.refresh_list(&manifest).await.is_ok() {
                self.net_apply().await?;
            }
        }
        self.net_status().await
    }

    /// Tries the direct way and a bridge now, and acts on it as the mode says.
    pub async fn net_check(&self) -> Result<NetCheck> {
        if !self.net_is_available().await? {
            return Err(MessengerError::Invalid("net_unavailable_own_servers".into()));
        }
        let (manifest, _) = self.relays.current_manifest().await?;
        let check = self.net.check(&manifest).await?;
        self.net_apply().await?;
        Ok(check)
    }

    /// Something failed that a throttled way would explain. Checks, unless
    /// it did so a moment ago.
    pub async fn net_trouble(&self) -> Result<Option<NetCheck>> {
        if !self.net_is_available().await? {
            return Ok(None);
        }
        if !self.net.check_is_due().await? {
            return Ok(None);
        }
        self.net_check().await.map(Some)
    }

    /// Called every few seconds while the app runs: notices relays that
    /// stay down, and tries the direct way once a day when nothing else
    /// gave a reason to.
    pub async fn net_watch(&self) -> Result<()> {
        // The registry of call nodes grows old on a clock of its own: the
        // tick asks it in the background when due, and only with the
        // project's servers, out of the silent mode and under the trust
        // level `any` (it keeps the rule itself, and notices the servers
        // or the silent mode coming back).
        self.call_registry_tick().await;
        if !self.net_is_available().await? {
            return Ok(());
        }
        let status = self.status().await?;
        let down = status.session_active
            && !status.silent_mode
            && status.relays_total > 0
            && status.relays_connected == 0;
        if self.net.relays_stuck(down) {
            self.net_trouble().await?;
        } else if status.session_active && self.net.quiet_check_is_due().await? {
            self.net_check().await?;
        }
        Ok(())
    }

    /// Beats for as long as it runs: `net_beat`, then a sleep of `beat`,
    /// over and over. What tells a wake is how long that sleep took by the
    /// wall clock, which goes on while the device sleeps (the clock of the
    /// timers does not) — never the time between two beats, which holds
    /// the beat's own time as well: on a busy app or a slow link a beat
    /// that waits seconds for the pool and the store looked like a sleep,
    /// and a wake closes every connection that does not answer at once.
    /// The host runs it on a task of its own.
    pub async fn net_beating(&self, beat: Duration) {
        beating(beat, std::time::SystemTime::now, tokio::time::sleep, |slept| self.net_beat(beat, slept)).await
    }

    /// Called every `beat` while the app runs (`net_beating`), with how long
    /// the sleep before it took by the wall clock (`Duration::ZERO` for the
    /// first, or for a host that runs no such sleep).
    ///
    /// After a sleep, connections that look open may carry nothing: each is
    /// asked for a sign of life and the silent ones are made anew at once,
    /// not minutes later when the pings of `nostr-sdk` would notice. A wake
    /// is shown as connected, like a start (`link`).
    ///
    /// Every beat looks at the relays for what the app shows, and tells the
    /// page when that changed. When a relay comes back, what waits in the
    /// outbox goes at once instead of after its backoff, and so does a
    /// transfer that waits for its next attempt. What a push brought and
    /// the phone showed is taken in on the beat (`take_pushed`).
    pub async fn net_beat(&self, beat: Duration, slept: Duration) {
        self.take_pushed().await;
        let pool = self.relays.pool().await;
        if let Some(gap) = self.net.beat(beat, slept) {
            self.net.woke();
            self.presence.woke();
            self.link.reset();
            self.outbox
                .hold_expiry(now() + crate::link::HOLD_EXPIRY_SECS);
            if !pool.is_silent() {
                let closed = pool.revive(REVIVE_PATIENCE).await;
                eprintln!(
                    "messenger net: woke after {} s; {closed} silent relay connections made anew",
                    gap.as_secs()
                );
            }
        }
        let up = messenger_core::Transport::status(&*pool)
            .await
            .relays
            .iter()
            .any(|r| r.state == messenger_core::traits::RelayState::Connected);
        let expected = self.session.lock().await.is_some() && !pool.is_silent();
        let seen = self.link.observe(Instant::now(), up, expected);
        if seen.changed {
            let _ = self.ui.send(UiEvent {
                name: "link".into(),
                payload: serde_json::json!({ "state": seen.state }),
            });
        }
        if seen.came_up {
            // What failed for want of a link goes now, not after its
            // backoff (up to two minutes); what a relay refused waits.
            if let Err(e) = self.outbox.link_back().await {
                eprintln!("messenger net: the outbox was not made due: {e}");
            }
            self.outbox.kick();
            self.media_network_back().await;
        }
        // The groups follow the session's catch-ups again (a relay that
        // connected again, a silence that ended): their own catch-up
        // moves its cursor only on an answer and has no tries of its own.
        if self.net.resync_is_due(&pool) {
            self.group_driver.resync().await;
        }
    }

    /// The housekeeping of an hour: a list that grew old, a hold that ran out.
    pub async fn net_tick(&self) -> Result<()> {
        let status = self.net_status().await?;
        if !status.available {
            return Ok(());
        }
        if status.mode != NetMode::Off && self.net.list_is_stale().await? {
            let (manifest, _) = self.relays.current_manifest().await?;
            if self.net.refresh_list(&manifest).await.is_ok() {
                self.net_apply().await?;
            }
        }
        if self.net.hold_is_over().await? {
            self.net_check().await?;
        }
        Ok(())
    }

    pub async fn net_bridge_add(&self, reference: &str) -> Result<NetStatus> {
        self.net.add_bridge(reference).await?;
        self.net_apply().await?;
        self.net_status().await
    }

    pub async fn net_bridge_remove(&self, id: &str) -> Result<NetStatus> {
        self.net.remove_bridge(id).await?;
        self.net_apply().await?;
        self.net_status().await
    }

    /// Looks at what the runtime tells the UI. A transfer that failed on the
    /// network (not on the file, not on what the server answered) is a sign
    /// that the direct way may be restricted: uploads run apart from the
    /// runtime, and this event is how their failures are heard of.
    pub async fn net_heard(&self, event: &UiEvent) {
        let media = event.name == "error" && event.payload["family"] == "media";
        if media
            && event.payload["error"]
                .as_str()
                .is_some_and(|e| e.contains("err.network"))
        {
            if let Err(e) = self.net_trouble().await {
                eprintln!("messenger net: check after a failed transfer: {e}");
            }
        }
    }

    pub async fn net_offer_dismiss(&self) -> Result<()> {
        self.net.dismiss_offer().await?;
        let _ = self.ui.send(UiEvent {
            name: "net".into(),
            payload: serde_json::json!({}),
        });
        Ok(())
    }
}

/// The bridge a text names: a link (`veydan://vlink/…`) or a reference
/// (`address:port#id`). A well-formed link of another type, such as
/// `veydan://bridge/…` (the word is kept for bridges to other networks),
/// is `net_bridge_link_type`; anything else is `net_bridge_invalid`.
fn bridge_of(text: &str) -> std::result::Result<BridgeRef, &'static str> {
    const INVALID: &str = "net_bridge_invalid";
    let text = text.trim();
    let reference = if text.starts_with(messenger_links::SCHEME) {
        match messenger_links::BridgeLink::parse(text) {
            Ok(link) => link.reference(),
            Err(messenger_links::LinkError::Type) => return Err("net_bridge_link_type"),
            Err(_) => return Err(INVALID),
        }
    } else {
        text.to_string()
    };
    reference.parse().map_err(|_| INVALID)
}

/// The signed manifest of the project through the bridges the last run
/// wrote down in the store of `config`, without the runtime: the shell asks
/// it so under the screen of a block of an update when the project's places
/// and GitHub are out of reach (internal/platform-spec.md 14.8). The store
/// is read and closed; `None` when no bridge is written down.
pub async fn manifest_bridge(
    config: &messenger_core::MessengerConfig,
    urls: &[String],
) -> Result<Option<messenger_transport::ManifestBridge>> {
    let store = Store::open_read_only(config).await?;
    let saved = messenger_notify::net::saved(&store).await;
    store.close().await;
    let bridges = saved?.bridges;
    if bridges.is_empty() {
        return Ok(None);
    }
    messenger_transport::ManifestBridge::over(bridges, urls).await.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_transport::EMBEDDED_MANIFEST_JSON;

    const ID: &str = "9c5f434def40ebc2879201642bab6c69063578c4a302aa92de5918b3663ffbfc";

    #[test]
    fn a_bridge_is_added_by_its_vlink_link_or_its_reference() {
        let by_link = bridge_of(&format!(" veydan://vlink/{ID}?a=203.0.113.7%3A443 ")).unwrap();
        let by_reference = bridge_of(&format!("203.0.113.7:443#{ID}")).unwrap();
        assert_eq!(by_link, by_reference);
        assert_eq!(by_link.to_string(), format!("203.0.113.7:443#{ID}"));
        let v6 = bridge_of(&format!(
            "veydan://vlink/{}?a=%5B2001%3Adb8%3A%3A1%5D%3A8443",
            ID.to_uppercase()
        ))
        .unwrap();
        assert_eq!(v6.addr.to_string(), "[2001:db8::1]:8443");
        assert_eq!(v6.id.to_string(), ID);
    }

    #[test]
    fn a_link_of_another_type_is_told_from_a_broken_one() {
        // `bridge` is kept for bridges to other networks: no alias.
        assert_eq!(
            bridge_of(&format!("veydan://bridge/{ID}?a=203.0.113.7%3A443")),
            Err("net_bridge_link_type")
        );
        assert_eq!(
            bridge_of(&format!("veydan://group/{ID}")),
            Err("net_bridge_link_type")
        );
        assert_eq!(
            bridge_of("veydan://vlink/abc?a=203.0.113.7%3A443"),
            Err("net_bridge_invalid")
        );
        assert_eq!(bridge_of("not a bridge"), Err("net_bridge_invalid"));
        assert_eq!(bridge_of("veydan:/"), Err("net_bridge_invalid"));
    }

    /// The embedded manifest with a registry and a bridge of its own: what
    /// a manifest of the project names (none is built into the app).
    fn manifest_with_registry() -> Manifest {
        let mut manifest = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        manifest.registries = vec!["https://registry.example.org/vlink".into()];
        manifest.bridges = vec![format!("198.51.100.9:8443#{}", "b".repeat(64))];
        manifest.validate().unwrap();
        manifest
    }

    /// The embedded manifest as one written before registries and bridges.
    fn manifest_without_registry() -> Manifest {
        let mut manifest = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        manifest.registries.clear();
        manifest.bridges.clear();
        manifest
    }

    async fn service() -> NetService {
        NetService {
            store: Store::open_in_memory().await.unwrap(),
            net: Net::new(),
            relays_down_since: std::sync::Mutex::new(None),
            asked: std::sync::atomic::AtomicUsize::new(0),
            resync_seen: std::sync::Mutex::new(None),
        }
    }

    #[test]
    fn the_projects_hosts_are_those_of_the_manifest_and_the_registries() {
        let manifest = manifest_with_registry();
        let hosts = project_hosts(&manifest);
        for url in manifest
            .relays
            .iter()
            .map(|r| &r.url)
            .chain(manifest.media.iter().map(|m| &m.url))
        {
            assert!(hosts.contains(&host_of(url).unwrap()), "{url}");
        }
        assert!(hosts.contains("registry.example.org"));
        assert!(hosts.iter().all(|h| !h.contains('/') && !h.contains(':')));
        // A manifest without registries names no host beyond its servers.
        assert!(!project_hosts(&manifest_without_registry()).contains("registry.example.org"));
    }

    #[tokio::test]
    async fn the_manifests_bridges_come_last_and_are_not_repeated() {
        let net = service().await;
        let manifest = manifest_with_registry();
        let from_manifest: BridgeRef = manifest.bridges[0].parse().unwrap();
        // Nothing of the user's: the manifest's bridge alone.
        assert_eq!(
            net.bridges(&manifest).await.unwrap(),
            vec![from_manifest.clone()]
        );

        // The user's own come first, the manifest's after them; one the
        // user added too is not named twice.
        net.add_bridge(&format!("203.0.113.7:443#{ID}"))
            .await
            .unwrap();
        net.add_bridge(&manifest.bridges[0]).await.unwrap();
        let mine: BridgeRef = format!("203.0.113.7:443#{ID}").parse().unwrap();
        assert_eq!(
            net.bridges(&manifest).await.unwrap(),
            vec![from_manifest.clone(), mine.clone()]
        );
        net.remove_bridge(&from_manifest.id.to_string())
            .await
            .unwrap();
        assert_eq!(
            net.bridges(&manifest).await.unwrap(),
            vec![mine.clone(), from_manifest.clone()]
        );

        // The one that carried last leads while it is known.
        settings::set(&net.store, KEY_LAST_GOOD, &manifest.bridges[0])
            .await
            .unwrap();
        assert_eq!(
            net.bridges(&manifest).await.unwrap(),
            vec![from_manifest, mine.clone()]
        );
        assert_eq!(
            net.bridges(&manifest_without_registry()).await.unwrap(),
            vec![mine]
        );
    }

    #[tokio::test]
    async fn a_manifest_without_registries_gives_no_registry_and_no_bridge() {
        let net = service().await;
        let manifest = manifest_without_registry();
        assert!(
            net.bridges(&manifest).await.unwrap().is_empty(),
            "no bridge is built in"
        );
        // Nothing is asked, and nothing is decided about the way.
        let refreshed = net.refresh_list(&manifest).await.unwrap_err().to_string();
        assert!(refreshed.contains("no registry is known"), "{refreshed}");
        let checked = net.check(&manifest).await.unwrap_err().to_string();
        assert!(checked.contains("no registry is known"), "{checked}");
        assert!(settings::get(&net.store, KEY_OFFER)
            .await
            .unwrap()
            .is_none());
        assert!(settings::get(&net.store, KEY_LIST).await.unwrap().is_none());
    }

    #[test]
    fn hosts_are_read_out_of_addresses() {
        assert_eq!(
            host_of("wss://Relay.Example.org").as_deref(),
            Some("relay.example.org")
        );
        assert_eq!(
            host_of("https://m.example.org:8443/vlink?x=1").as_deref(),
            Some("m.example.org")
        );
        assert_eq!(
            host_of("https://m.example.org?key=1").as_deref(),
            Some("m.example.org")
        );
        assert_eq!(host_of("not an address"), None);
        // As the clients read it: IPv6 whole, never what goes before an `@`.
        assert_eq!(host_of("wss://[2001:db8::1]:443").as_deref(), Some("[2001:db8::1]"));
        assert_eq!(
            host_of("https://user:pass@eu-1-media.veydan.net/b").as_deref(),
            Some("eu-1-media.veydan.net")
        );
        for url in ["wss://[2001:db8::1]:443/", "https://user:pass@eu-1-media.veydan.net/b"] {
            let read = reqwest::Url::parse(url).unwrap();
            assert_eq!(host_of(url).as_deref(), read.host_str(), "{url}");
        }
    }

    #[test]
    fn a_verdict_is_what_carried() {
        assert_eq!(decide(true, false), Verdict::Direct);
        assert_eq!(decide(true, true), Verdict::Direct);
        assert_eq!(decide(false, true), Verdict::Restricted);
        assert_eq!(decide(false, false), Verdict::Offline);
    }

    #[test]
    fn off_offers_once_and_respects_not_now() {
        let now = 1_000_000;
        assert_eq!(
            step(NetMode::Off, Verdict::Restricted, now, None, None),
            Step::Offer
        );
        // Declined an hour ago: quiet.
        assert_eq!(
            step(NetMode::Off, Verdict::Restricted, now, Some(now - 3600), None),
            Step::Nothing
        );
        // Declined long ago: asked again.
        assert_eq!(
            step(
                NetMode::Off,
                Verdict::Restricted,
                now,
                Some(now - OFFER_QUIET_SECS),
                None
            ),
            Step::Offer
        );
        // The trouble went away: so does the offer.
        assert_eq!(
            step(NetMode::Off, Verdict::Direct, now, None, None),
            Step::Withdraw
        );
    }

    #[test]
    fn auto_holds_the_bridge_and_lets_go() {
        let now = 1_000_000;
        assert_eq!(
            step(NetMode::Auto, Verdict::Restricted, now, None, None),
            Step::Hold {
                until: now + AUTO_HOLD_SECS
            }
        );
        assert_eq!(
            step(NetMode::Auto, Verdict::Direct, now, None, None),
            Step::Release
        );
    }

    #[test]
    fn a_direct_way_that_failed_soon_after_it_was_gone_back_to_is_not_trusted_for_a_week() {
        let now = 1_000_000;
        let hold = |released_at| step(NetMode::Auto, Verdict::Restricted, now, None, released_at);
        assert_eq!(
            hold(Some(now - 60)),
            Step::Hold {
                until: now + AUTO_HOLD_LONG_SECS
            }
        );
        assert_eq!(
            hold(Some(now - AUTO_RELAPSE_SECS + 1)),
            Step::Hold {
                until: now + AUTO_HOLD_LONG_SECS
            }
        );
        // Left long ago, or by a clock that went back: the usual day.
        for released_at in [Some(now - AUTO_RELAPSE_SECS), Some(now + 60), None] {
            assert_eq!(
                hold(released_at),
                Step::Hold {
                    until: now + AUTO_HOLD_SECS
                }
            );
        }
    }

    #[test]
    fn a_check_that_found_no_way_is_made_again_soon_and_then_less_often() {
        let mut pause = None;
        let mut seen = Vec::new();
        for _ in 0..6 {
            let next = pause_after(Verdict::Offline, pause);
            seen.push(next);
            pause = Some(next);
        }
        assert_eq!(seen, vec![60, 120, 240, 480, 600, 600]);
        // A way was found: the ten minutes again, and a minute after the
        // next check that finds none.
        for verdict in [Verdict::Direct, Verdict::Restricted] {
            assert_eq!(pause_after(verdict, Some(120)), CHECK_EVERY_SECS);
            assert_eq!(pause_after(verdict, None), CHECK_EVERY_SECS);
        }
    }

    #[tokio::test]
    async fn the_pause_of_the_last_check_says_when_the_next_is_due() {
        let net = service().await;
        assert!(net.check_is_due().await.unwrap(), "never checked");
        let set = |key: &'static str, value: i64| {
            let store = net.store.clone();
            async move { settings::set(&store, key, &value.to_string()).await.unwrap() }
        };
        set(KEY_CHECKED, now() - 90).await;
        assert!(!net.check_is_due().await.unwrap(), "ten minutes by default");
        set(KEY_CHECK_PAUSE, 60).await;
        assert!(net.check_is_due().await.unwrap(), "a minute after no way");
        set(KEY_CHECK_PAUSE, 120).await;
        assert!(!net.check_is_due().await.unwrap());
        // A pause that makes no sense is read as the nearest that does.
        set(KEY_CHECK_PAUSE, 0).await;
        set(KEY_CHECKED, now() - 30).await;
        assert!(!net.check_is_due().await.unwrap());
        net.set_mode(NetMode::On).await.unwrap();
        set(KEY_CHECKED, 0).await;
        assert!(!net.check_is_due().await.unwrap(), "always on: no check");
    }

    #[test]
    fn the_relays_are_asked_of_a_bridge_by_host_and_port() {
        let mut manifest = manifest_with_registry();
        let targets: Vec<String> = relay_targets(&manifest).iter().map(Target::to_string).collect();
        assert_eq!(targets.len(), manifest.relays.len());
        assert!(targets.iter().all(|t| t.ends_with(":443")), "{targets:?}");
        manifest.relays[0].url = "wss://relay.example.org:8443/x".into();
        assert_eq!(relay_targets(&manifest)[0].to_string(), "relay.example.org:8443");
    }

    #[test]
    fn no_network_changes_nothing_and_on_is_left_alone() {
        for mode in [NetMode::Off, NetMode::On, NetMode::Auto] {
            assert_eq!(step(mode, Verdict::Offline, 1, None, None), Step::Nothing);
        }
        for verdict in [Verdict::Direct, Verdict::Restricted, Verdict::Offline] {
            assert_eq!(step(NetMode::On, verdict, 1, None, None), Step::Nothing);
        }
    }

    /// A wake is told by how long the sleep between two beats took by the
    /// wall clock, not by the time between them: a beat that itself took
    /// 15 s, followed by a sleep of 2 s, is no wake (the time between the
    /// two beats was 17 s); a sleep that took 15 s is one.
    #[tokio::test]
    async fn a_wake_is_told_by_the_sleep_alone() {
        use std::sync::{Arc, Mutex};
        const BEAT: Duration = Duration::from_secs(2);
        let clock = Arc::new(Mutex::new(std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000)));
        let advance = |clock: &Mutex<std::time::SystemTime>, by: Duration| *clock.lock().unwrap() += by;
        let (seen, done) = (Arc::new(Mutex::new(Vec::new())), Arc::new(tokio::sync::Notify::new()));
        let mut sleeps = 0;
        let beats = beating(
            BEAT,
            { let clock = clock.clone(); move || *clock.lock().unwrap() },
            |beat| {
                sleeps += 1;
                // The third sleep is the device's: a quarter of a minute.
                advance(&clock, if sleeps == 3 { Duration::from_secs(15) } else { beat });
                std::future::ready(())
            },
            |slept| {
                let (clock, seen, done) = (clock.clone(), seen.clone(), done.clone());
                async move {
                    let n = {
                        let mut seen = seen.lock().unwrap();
                        seen.push(slept);
                        seen.len()
                    };
                    match n {
                        // A slow beat: the pool, the store, a resync.
                        2 => advance(&clock, Duration::from_secs(15)),
                        4 => {
                            done.notify_one();
                            std::future::pending::<()>().await;
                        }
                        _ => {}
                    }
                }
            },
        );
        tokio::select! {
            _ = beats => unreachable!("beats for ever"),
            _ = done.notified() => {}
        }
        let seen = seen.lock().unwrap().clone();
        let secs = |s: u64| Duration::from_secs(s);
        assert_eq!(seen, [secs(0), secs(2), secs(2), secs(15)], "what each beat is told");
        let net = service().await;
        let woke: Vec<_> = seen.iter().map(|slept| net.beat(BEAT, *slept)).collect();
        assert_eq!(woke, [None, None, None, Some(secs(15))], "the slow beat is no wake, the long sleep is");
        assert_eq!(net.beat(BEAT, BEAT + WAKE_GAP - Duration::from_millis(1)), None);
        assert_eq!(net.beat(BEAT, BEAT + WAKE_GAP), Some(BEAT + WAKE_GAP));
    }
}
