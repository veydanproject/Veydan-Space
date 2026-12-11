// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Relay configuration glue: manifest → `msg_relays` → live `RelayPool`.
//!
//! The transport crate knows how to diff a manifest and how to talk to
//! relays; the store knows how to persist rows. This service sequences the
//! two and owns the pool instance, rebuilding it when the signer changes.

use messenger_core::traits::RelayState;
use messenger_core::{MessengerError, RelayUrl, Result, Transport};
use messenger_store::{relays as repo, servers, settings, Store};
use messenger_transport::manifest::{diff_relays, StoredRelay, REGION_DEFAULT};
use messenger_transport::{Manifest, RelayChanges, RelayConfig, RelayPool, EMBEDDED_MANIFEST_JSON, PROJECT_MANIFEST_PUBKEY};
use nostr::key::Keys;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

const KEY_SERIAL: &str = "manifest.serial";
const KEY_ISSUED_AT: &str = "manifest.issued_at";
const KEY_REGION: &str = "manifest.region";
pub(crate) const KEY_SILENT: &str = repo::KEY_SILENT;
pub(crate) const KEY_MODE: &str = "servers.mode";
/// The document of the manifest in use, written for the record (and for an
/// older build after a downgrade). Never read back: see `KEY_SIGNED`.
const KEY_JSON: &str = "manifest.json";
/// The event the project signed, of a manifest that came from a place.
/// Its signature is checked at every read.
const KEY_SIGNED: &str = "manifest.signed";
const KEY_ORIGIN: &str = "manifest.origin";
const KEY_CHECKED_AT: &str = "manifest.checked_at";

/// Origin of a manifest that came with the app.
pub const ORIGIN_EMBEDDED: &str = "embedded";

/// Whose servers the messenger uses. Until the user picks one, the
/// messenger talks to nobody.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServersMode {
    /// The project's servers, from its signed manifest.
    Veydan,
    /// Only servers the user added; nothing goes to the project.
    Own,
}

impl ServersMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Veydan => "veydan",
            Self::Own => "own",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "veydan" => Some(Self::Veydan),
            "own" => Some(Self::Own),
            _ => None,
        }
    }
}

/// What a manifest check found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCheck {
    /// The manifest in use after the check: its URL, or `embedded`.
    pub origin: String,
    pub serial: u64,
    /// A newer manifest was applied by this check.
    pub updated: bool,
    /// Why the project's manifest could not be fetched, if it could not.
    pub error: Option<String>,
}

/// One relay as the UI sees it: stored configuration plus live state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelayView {
    pub url: String,
    pub relay_id: Option<String>,
    pub source: String,
    pub regions: Vec<String>,
    pub read: bool,
    pub write: bool,
    pub enabled: bool,
    /// `nip42` | `api_key` | none. The key itself is never exposed.
    pub auth_type: Option<String>,
    pub state: RelayState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ManifestInfo {
    pub serial: Option<u64>,
    pub issued_at: Option<i64>,
    pub region: String,
    /// Regions the embedded manifest knows about (for the region picker).
    pub regions: Vec<String>,
    pub silent_mode: bool,
    pub mode: Option<ServersMode>,
    /// Where the manifest in use came from: a URL, or `embedded`.
    pub origin: String,
    /// When the project's manifest was last asked for (unix seconds).
    pub checked_at: Option<i64>,
}

pub struct RelayService {
    store: Store,
    pool: RwLock<Arc<RelayPool>>,
    /// The key (hex) a stored manifest has to be signed by: the project's,
    /// or the one `MessengerRuntime::set_manifest_remote` was given.
    pinned: std::sync::RwLock<String>,
    /// Counts the manifests applied and remembered (`adopt`): who follows
    /// the manifest in use (the update the network asks for, read by the
    /// shell) reads it again when it moves.
    adopted: tokio::sync::watch::Sender<u64>,
    /// See [`Self::generation`].
    generation: AtomicU64,
}

impl RelayService {
    /// Build the service and the first pool. With the Veydan servers chosen,
    /// a manifest newer than the applied one (an app update) is applied.
    /// Loads rows and connects (unless silent, or no servers chosen yet).
    pub async fn init(store: Store, signer: Option<Keys>) -> Result<Self> {
        let svc = Self {
            store,
            pool: RwLock::new(Arc::new(RelayPool::new(signer))),
            pinned: std::sync::RwLock::new(PROJECT_MANIFEST_PUBKEY.to_string()),
            adopted: tokio::sync::watch::channel(0).0,
            generation: AtomicU64::new(0),
        };
        if svc.servers_mode().await? == Some(ServersMode::Veydan) {
            let (current, _, _) = svc.in_use().await?;
            if current.passes_anti_rollback(svc.manifest_serial().await?) {
                // A manifest of the update naming the relay of a private
                // server here is not applied; the app starts on the rows
                // it has, and the page says why when the user chooses.
                match svc.adopt_current(false).await {
                    Err(e) if servers::is_server_is_home(&e) => {
                        eprintln!("messenger relays: the manifest of this build is not applied: {e}");
                    }
                    other => {
                        other?;
                    }
                }
            }
        }
        if svc.is_silent().await? {
            svc.pool.read().await.set_silent(true).await;
        }
        svc.reload().await?;
        Ok(svc)
    }

    pub async fn pool(&self) -> Arc<RelayPool> {
        self.pool.read().await.clone()
    }

    /// Swap the signer: the pool is rebuilt because nostr-sdk binds the
    /// authenticator at construction. Subscriptions are the caller's to redo.
    pub async fn set_signer(&self, signer: Option<Keys>) -> Result<()> {
        let silent = self.is_silent().await?;
        let fresh = Arc::new(RelayPool::new(signer));
        if silent {
            fresh.set_silent(true).await;
        }
        let old = {
            let mut guard = self.pool.write().await;
            std::mem::replace(&mut *guard, fresh)
        };
        old.shutdown().await;
        let reloaded = self.reload().await;
        self.moved();
        reloaded
    }

    /// Grows at every change of what the servers in use are for this
    /// device and of who signs: a manifest applied, the region, whose
    /// servers are used, the key a stored manifest is to be signed by, the
    /// signer of the pool. Who keeps what it read of them (the hosts of
    /// Veydan Cloud the app sends to) reads again when it moved. It moves
    /// after the change is written: a reader that took the generation
    /// before it read finds the change or a newer generation.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn moved(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    // ─── Manifest ───────────────────────────────────────────────────────────

    pub async fn manifest_serial(&self) -> Result<Option<u64>> {
        Ok(settings::get(&self.store, KEY_SERIAL)
            .await?
            .and_then(|s| s.parse().ok()))
    }

    pub async fn region(&self) -> Result<String> {
        Ok(settings::get(&self.store, KEY_REGION)
            .await?
            .unwrap_or_else(|| REGION_DEFAULT.to_string()))
    }

    pub async fn manifest_info(&self) -> Result<ManifestInfo> {
        let (current, origin) = self.current_manifest().await?;
        // Of the manifest in use: the serial applied may stand above it
        // while a stored copy is not taken (`behind_applied`).
        let applied = self.manifest_serial().await?;
        Ok(ManifestInfo {
            serial: applied.map(|_| current.serial),
            issued_at: applied.map(|_| current.issued_at),
            region: self.region().await?,
            regions: current.regions,
            silent_mode: self.is_silent().await?,
            mode: self.servers_mode().await?,
            origin,
            checked_at: self.manifest_checked_at().await?,
        })
    }

    pub async fn servers_mode(&self) -> Result<Option<ServersMode>> {
        Ok(settings::get(&self.store, KEY_MODE)
            .await?
            .as_deref()
            .and_then(ServersMode::parse))
    }

    /// Record the choice. Applying what it means (manifest rows in or out)
    /// is the caller's: see `MessengerRuntime::servers_use_*`.
    pub async fn set_servers_mode(&self, mode: ServersMode) -> Result<()> {
        let written = settings::set(&self.store, KEY_MODE, mode.as_str()).await;
        self.moved();
        written
    }

    /// The key a stored manifest has to be signed by from now on.
    pub fn set_pinned(&self, pinned: &str) {
        *self.pinned.write().expect("pinned key") = pinned.to_string();
        self.moved();
    }

    /// The best manifest this install knows and where it came from: the
    /// stored one, unless the app brought a newer one.
    pub async fn current_manifest(&self) -> Result<(Manifest, String)> {
        let (m, origin, _) = self.in_use().await?;
        Ok((m, origin))
    }

    /// The manifest in use as it came: the event the project signed, kept
    /// as it was fetched (`KEY_SIGNED`), or `None` while the one built into
    /// the app ([`EMBEDDED_MANIFEST_JSON`]) is in use. What the shell reads
    /// the update the network asks for from: its parser, not this build's
    /// `Manifest`, so a field this build does not know is not lost.
    pub async fn manifest_in_use_signed(&self) -> Result<Option<String>> {
        Ok(self.in_use().await?.2)
    }

    /// Moves at every manifest applied and remembered: then
    /// [`Self::manifest_in_use_signed`] may say another.
    pub fn watch_adopted(&self) -> tokio::sync::watch::Receiver<u64> {
        self.adopted.subscribe()
    }

    /// The manifest in use is older than the one applied last: the stored
    /// one was not taken (`in_use`), and the rows stand as it left them.
    pub async fn behind_applied(&self) -> Result<bool> {
        let applied = self.manifest_serial().await?;
        let in_use = self.in_use().await?.0.serial;
        Ok(applied.is_some_and(|s| s > in_use))
    }

    /// The manifest in use, its origin and, for one that came from a place,
    /// the event the project signed. The settings are a file anyone with the
    /// device may edit: a stored manifest counts only with a good signature
    /// of the pinned key, checked here at every read, and otherwise the one
    /// built into the app stands. The bare document of `KEY_JSON` (all an
    /// older build kept) is not taken: the next check fetches the signed one.
    async fn in_use(&self) -> Result<(Manifest, String, Option<String>)> {
        let embedded = Manifest::parse_content(EMBEDDED_MANIFEST_JSON)?;
        let Some(signed) = settings::get(&self.store, KEY_SIGNED).await? else {
            return Ok((embedded, ORIGIN_EMBEDDED.into(), None));
        };
        let pinned = self.pinned.read().expect("pinned key").clone();
        match Manifest::parse_signed(&signed, Some(&pinned)) {
            Ok(m) if m.serial >= embedded.serial => {
                let origin = settings::get(&self.store, KEY_ORIGIN)
                    .await?
                    .unwrap_or_else(|| ORIGIN_EMBEDDED.into());
                Ok((m, origin, Some(signed)))
            }
            Ok(_) => Ok((embedded, ORIGIN_EMBEDDED.into(), None)),
            Err(e) => {
                eprintln!("messenger relays: the stored manifest is not taken ({e}): the built-in one is used");
                Ok((embedded, ORIGIN_EMBEDDED.into(), None))
            }
        }
    }

    /// Apply a manifest the project signed (`signed`, the event as it was
    /// fetched from `origin`) and remember it as the one in use. Refused,
    /// and nothing changes, unless the pinned key signed it.
    pub async fn adopt_signed(&self, signed: &str, origin: &str, force: bool) -> Result<Manifest> {
        let pinned = self.pinned.read().expect("pinned key").clone();
        let m = Manifest::parse_signed(signed, Some(&pinned))?;
        self.adopt(&m, origin, Some(signed), force).await?;
        Ok(m)
    }

    /// Apply the manifest in use again (a region switch, the Veydan
    /// servers chosen anew, an app that brought a newer built-in one).
    pub async fn adopt_current(&self, force: bool) -> Result<RelayChanges> {
        let (m, origin, signed) = self.in_use().await?;
        self.adopt(&m, &origin, signed.as_deref(), force).await
    }

    /// Apply `m` and remember it as the manifest in use: with the event
    /// the project signed, or none for the built-in one.
    async fn adopt(&self, m: &Manifest, origin: &str, signed: Option<&str>, force: bool) -> Result<RelayChanges> {
        let changes = self.apply_manifest(m, force).await?;
        settings::set(&self.store, KEY_JSON, &serde_json::to_string(m)?).await?;
        settings::set(&self.store, KEY_ORIGIN, origin).await?;
        match signed {
            Some(s) => settings::set(&self.store, KEY_SIGNED, s).await?,
            None => settings::delete(&self.store, KEY_SIGNED).await?,
        }
        self.adopted.send_modify(|n| *n = n.wrapping_add(1));
        self.moved();
        Ok(changes)
    }

    /// Tests: adopt `m` as if the project had signed it, by a key made for
    /// the test and pinned from now on.
    #[cfg(test)]
    pub(crate) async fn adopt_for_test(&self, m: &Manifest, force: bool) -> Result<Manifest> {
        let keys = Keys::generate();
        self.set_pinned(&keys.public_key().to_hex());
        self.adopt_signed(&m.sign(&keys)?, "test", force).await
    }

    pub async fn manifest_checked_at(&self) -> Result<Option<i64>> {
        Ok(settings::get(&self.store, KEY_CHECKED_AT)
            .await?
            .and_then(|s| s.parse().ok()))
    }

    pub async fn set_manifest_checked_at(&self, at: i64) -> Result<()> {
        settings::set(&self.store, KEY_CHECKED_AT, &at.to_string()).await
    }

    /// Own servers: the rows a manifest brought go away, the user's stay.
    pub async fn drop_manifest_relays(&self) -> Result<()> {
        for r in repo::list(&self.store).await? {
            if r.source == repo::SOURCE_MANIFEST {
                repo::delete(&self.store, &r.url).await?;
            }
        }
        self.reload().await
    }

    /// `server_is_home` when a relay `m` names for the current region is
    /// the relay of a private server of this device (one put in as the
    /// private server «Veydan» while the own servers were chosen): applied,
    /// its row would be the home set's while the server is private, and a
    /// wrap of the home set from that relay would be filed in a private
    /// chat. The server is to be removed first.
    pub async fn refuse_private_relays(&self, m: &Manifest) -> Result<()> {
        let region = self.region().await?;
        for r in m.relays_for_region(&region) {
            if let Some(row) = servers::private_by_relay(&self.store, &r.url).await? {
                return Err(servers::server_is_home(&row));
            }
        }
        Ok(())
    }

    /// The manifest in use, refused as `apply_manifest` would refuse it
    /// (`refuse_private_relays`): asked before the Veydan servers are
    /// chosen, so a refusal leaves the choice as it was.
    pub async fn refuse_current_private_relays(&self) -> Result<()> {
        let (m, _, _) = self.in_use().await?;
        self.refuse_private_relays(&m).await
    }

    /// Apply `m` for the current region. Refused when the serial does not
    /// advance, unless `force` (region switch re-applies the same manifest),
    /// and when one of its relays is a private server's
    /// (`refuse_private_relays`): nothing is written then.
    pub async fn apply_manifest(&self, m: &Manifest, force: bool) -> Result<RelayChanges> {
        if !force && !m.passes_anti_rollback(self.manifest_serial().await?) {
            return Err(MessengerError::Invalid(format!(
                "manifest serial {} does not advance past the applied one",
                m.serial
            )));
        }
        self.refuse_private_relays(m).await?;
        let region = self.region().await?;
        let target = m.relays_for_region(&region);
        let stored: Vec<StoredRelay> = repo::list(&self.store)
            .await?
            .into_iter()
            .filter(|r| r.source == repo::SOURCE_MANIFEST)
            .filter_map(|r| {
                Some(StoredRelay {
                    id: r.relay_id?,
                    url: RelayUrl::parse(&r.url)?,
                })
            })
            .collect();
        let changes = diff_relays(&stored, &target);

        for (_, old, new) in &changes.renamed {
            repo::migrate_url(&self.store, old.as_str(), new.as_str()).await?;
        }
        for url in &changes.removed {
            repo::delete(&self.store, url.as_str()).await?;
        }
        for r in changes
            .added
            .iter()
            .chain(changes.kept.iter())
            .chain(target_renamed(&changes, &target))
        {
            repo::upsert(
                &self.store,
                &repo::RelayUpsert {
                    url: RelayUrl::parse(&r.url)
                        .map(|u| u.as_str().to_string())
                        .unwrap_or_else(|| r.url.clone()),
                    relay_id: Some(r.id.clone()),
                    source: repo::SOURCE_MANIFEST.into(),
                    regions: r.regions.clone(),
                    read: r.read,
                    write: r.write,
                    enabled: true,
                    auth_type: r.auth.as_ref().map(|a| a.type_name().to_string()),
                    auth_secret: r.auth.as_ref().and_then(|a| a.secret().map(String::from)),
                    server_id: None,
                },
                false,
            )
            .await?;
        }
        // The serial applied never goes back, not even when the built-in
        // manifest is applied again with `force` (a region switch, the
        // Veydan servers chosen anew) over the rows of a newer one whose
        // stored copy was not taken: the next check is then due at once
        // (`behind_applied`), and a signed copy older than the rows on
        // this device is not taken for newer (`manifest_check`).
        let applied = self.manifest_serial().await?;
        if applied.is_none_or(|a| m.serial >= a) {
            settings::set(&self.store, KEY_SERIAL, &m.serial.to_string()).await?;
            settings::set(&self.store, KEY_ISSUED_AT, &m.issued_at.to_string()).await?;
        }
        self.reload().await?;
        Ok(changes)
    }

    /// Change region and re-apply the manifest in use for it.
    pub async fn set_region(&self, region: &str) -> Result<()> {
        let region = region.trim();
        if region.is_empty()
            || !region
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '*')
        {
            return Err(MessengerError::Invalid(
                "region must be alphanumeric".into(),
            ));
        }
        let written = settings::set(&self.store, KEY_REGION, region).await;
        self.moved();
        written?;
        if self.servers_mode().await? == Some(ServersMode::Veydan) {
            self.adopt_current(true).await?;
        }
        Ok(())
    }

    // ─── Relay rows ─────────────────────────────────────────────────────────

    pub async fn list(&self) -> Result<Vec<RelayView>> {
        let rows = repo::list(&self.store).await?;
        let status = self.pool.read().await.status().await;
        Ok(rows
            .into_iter()
            .map(|r| {
                let state = status
                    .relays
                    .iter()
                    .find(|s| s.url.as_str() == r.url)
                    .map(|s| s.state)
                    .unwrap_or(RelayState::Disconnected);
                RelayView {
                    regions: r.regions(),
                    url: r.url,
                    relay_id: r.relay_id,
                    source: r.source,
                    read: r.read,
                    write: r.write,
                    enabled: r.enabled,
                    auth_type: r.auth_type,
                    state,
                }
            })
            .collect())
    }

    /// The enabled relay rows of one server: `None` the home set.
    pub(crate) async fn enabled_of(&self, server: Option<&str>) -> Result<Vec<repo::RelayRow>> {
        Ok(repo::list(&self.store)
            .await?
            .into_iter()
            .filter(|r| r.enabled && r.server_id.as_deref() == server)
            .collect())
    }

    pub async fn add_user(&self, url: &str, api_key: Option<String>) -> Result<RelayView> {
        let parsed = RelayUrl::parse(url).ok_or_else(|| {
            MessengerError::Invalid("relay url must be ws:// or wss:// with a host".into())
        })?;
        // A private server's relay is that server's: an own relay of the
        // home set it is not, whatever its spelling.
        if let Some(row) = servers::private_by_relay(&self.store, parsed.as_str()).await? {
            return Err(servers::server_is_home(&row));
        }
        if repo::get(&self.store, parsed.as_str()).await?.is_some() {
            return Err(MessengerError::Invalid(
                "this relay is already configured".into(),
            ));
        }
        repo::upsert(
            &self.store,
            &repo::RelayUpsert {
                url: parsed.as_str().to_string(),
                relay_id: None,
                source: repo::SOURCE_USER.into(),
                regions: vec![],
                read: true,
                write: true,
                enabled: true,
                auth_type: api_key.as_ref().map(|_| "api_key".to_string()),
                auth_secret: api_key.filter(|k| !k.trim().is_empty()),
                server_id: None,
            },
            true,
        )
        .await?;
        self.reload().await?;
        self.list()
            .await?
            .into_iter()
            .find(|v| v.url == parsed.as_str())
            .ok_or_else(|| MessengerError::Storage("relay vanished after insert".into()))
    }

    /// Only user relays can be removed; manifest relays are disabled instead.
    pub async fn remove_user(&self, url: &str) -> Result<()> {
        let Some(row) = repo::get(&self.store, url).await? else {
            return Ok(());
        };
        if row.source != repo::SOURCE_USER {
            return Err(MessengerError::Invalid(
                "manifest relays cannot be removed; disable them".into(),
            ));
        }
        repo::delete(&self.store, url).await?;
        self.reload().await
    }

    pub async fn set_enabled(&self, url: &str, enabled: bool) -> Result<()> {
        if repo::get(&self.store, url).await?.is_none() {
            return Err(MessengerError::Invalid("unknown relay".into()));
        }
        repo::set_enabled(&self.store, url, enabled).await?;
        self.reload().await
    }

    // ─── Silent mode ────────────────────────────────────────────────────────

    pub async fn is_silent(&self) -> Result<bool> {
        settings::get_bool(&self.store, KEY_SILENT, false).await
    }

    pub async fn set_silent(&self, on: bool) -> Result<()> {
        settings::set_bool(&self.store, KEY_SILENT, on).await?;
        self.pool.read().await.set_silent(on).await;
        Ok(())
    }

    /// Push the enabled rows into the live pool. Until the user has chosen
    /// whose servers to use, the pool gets none and connects nowhere.
    pub async fn reload(&self) -> Result<()> {
        let Some(mode) = self.servers_mode().await? else {
            return self.pool.read().await.set_relays(Vec::new()).await;
        };
        let rows = repo::list(&self.store).await?;
        self.keep_home_servers(&rows, mode).await?;
        let relays: Vec<RelayConfig> = rows
            .into_iter()
            .filter(|r| r.enabled)
            .filter_map(|r| {
                Some(RelayConfig {
                    url: RelayUrl::parse(&r.url)?,
                    read: r.read,
                    write: r.write,
                    api_key: r.auth_secret,
                    // NULL for every relay of the home set.
                    server_id: r.server_id,
                })
            })
            .collect();
        self.pool.read().await.set_relays(relays).await
    }

    /// The `home` servers of `msg_servers`, as the relays of the home set
    /// stand: one row per relay url, made when the relay comes (the Veydan
    /// servers chosen, a manifest applied, a relay of mine added), gone
    /// when it goes. One row per relay rather than one for the whole set:
    /// a server is one relay with its key, the home set of the manifest is
    /// several of them, and a group's relay is told a home one by its own
    /// row, the same way in both modes. Disabled relays keep their row: the
    /// server is still mine.
    async fn keep_home_servers(&self, rows: &[repo::RelayRow], mode: ServersMode) -> Result<()> {
        let home: Vec<&repo::RelayRow> = rows.iter().filter(|r| r.server_id.is_none()).collect();
        let wanted: std::collections::HashSet<String> = home.iter().map(|r| servers::id_of(&r.url)).collect();
        for old in servers::home(&self.store).await? {
            if !wanted.contains(&old.id) {
                servers::remove(&self.store, &old.id).await?;
            }
        }
        for r in home {
            // A relay already known as a private server's stays that.
            if servers::by_relay_url(&self.store, &r.url).await?.is_some_and(|s| s.is_private()) {
                continue;
            }
            let push_mode = if mode == ServersMode::Veydan && r.source == repo::SOURCE_MANIFEST {
                servers::PUSH_VEYDAN
            } else {
                servers::PUSH_OFF
            };
            servers::put(
                &self.store,
                &servers::ServerRow {
                    id: String::new(),
                    kind: servers::KIND_HOME.into(),
                    name: r.relay_id.clone(),
                    relay_url: r.url.clone(),
                    relay_key: r.auth_secret.clone(),
                    media_url: None,
                    call_node: None,
                    push_mode: push_mode.into(),
                    source: Some(r.source.clone()),
                    added_at: 0,
                    access: servers::ACCESS_OPEN.into(),
                },
            )
            .await?;
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        self.pool.read().await.shutdown().await;
    }
}

/// Renamed entries need their (new) manifest definition upserted too.
fn target_renamed<'a>(
    changes: &'a RelayChanges,
    target: &'a [&'a messenger_transport::ManifestRelay],
) -> impl Iterator<Item = &'a messenger_transport::ManifestRelay> + 'a {
    target
        .iter()
        .copied()
        .filter(move |t| changes.renamed.iter().any(|(id, _, _)| id == &t.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_transport::manifest::{ManifestRelay, FORMAT, VERSION};

    /// A store where the user chose the Veydan servers.
    async fn veydan_store() -> Store {
        let store = Store::open_in_memory().await.unwrap();
        settings::set(&store, KEY_MODE, "veydan").await.unwrap();
        store
    }

    fn manifest(serial: u64, relays: Vec<(&str, &str, &str)>) -> Manifest {
        Manifest {
            format: FORMAT.into(),
            v: VERSION,
            serial,
            issued_at: 1,
            regions: vec!["default".into(), "ru".into()],
            relays: relays
                .into_iter()
                .map(|(id, url, region)| ManifestRelay {
                    id: id.into(),
                    url: url.into(),
                    regions: vec![region.into()],
                    read: true,
                    write: true,
                    auth: None,
                })
                .collect(),
            media: vec![],
            sources: vec![],
            push: vec![],
            calls: vec![],
            storage: vec![],
            registries: vec![],
            bridges: vec![],
            banned_keys: vec![],
            banned_groups: vec![],
            updates: None,
        }
    }

    #[tokio::test]
    async fn init_applies_embedded_manifest_once_and_upgrades_older_installs() {
        let store = veydan_store().await;
        let svc = RelayService::init(store.clone(), None).await.unwrap();
        let embedded = Manifest::parse_content(EMBEDDED_MANIFEST_JSON)
            .unwrap()
            .serial;
        assert_eq!(svc.manifest_serial().await.unwrap(), Some(embedded));
        let n = svc.list().await.unwrap().len();
        assert!(n >= 1);
        let again = RelayService::init(store.clone(), None).await.unwrap();
        assert_eq!(
            again.list().await.unwrap().len(),
            n,
            "second init does not duplicate rows"
        );
        svc.shutdown().await;
        again.shutdown().await;

        // An install that applied an older manifest gets the embedded one on start.
        settings::set(&store, KEY_SERIAL, "1").await.unwrap();
        let upgraded = RelayService::init(store.clone(), None).await.unwrap();
        assert_eq!(upgraded.manifest_serial().await.unwrap(), Some(embedded));
        upgraded.shutdown().await;

        // A newer (remotely applied) manifest is not rolled back by the embedded one.
        settings::set(&store, KEY_SERIAL, "99").await.unwrap();
        let kept = RelayService::init(store, None).await.unwrap();
        assert_eq!(kept.manifest_serial().await.unwrap(), Some(99));
        kept.shutdown().await;
    }

    /// The trap of a field new to the app (`banned_keys`): a build that
    /// did not know it kept the signed event as it came, and its own
    /// document without the field. The build that knows it reads the
    /// event again, so the field is there from its first start, with no
    /// newer serial needed; the stripped document is never taken.
    #[tokio::test]
    async fn a_field_an_older_build_did_not_know_is_read_from_the_event_it_kept() {
        let store = veydan_store().await;
        let keys = Keys::generate();
        let banned = "ab".repeat(32);
        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.serial += 1;
        m.banned_keys = vec![banned.clone()];
        let signed = m.sign(&keys).unwrap();
        let mut stripped = m.clone();
        stripped.banned_keys.clear();
        settings::set(&store, KEY_SIGNED, &signed).await.unwrap();
        settings::set(&store, KEY_JSON, &serde_json::to_string(&stripped).unwrap()).await.unwrap();
        settings::set(&store, KEY_ORIGIN, "https://example.test/m.json").await.unwrap();
        settings::set(&store, KEY_SERIAL, &m.serial.to_string()).await.unwrap();

        let svc = RelayService::init(store.clone(), None).await.unwrap();
        svc.set_pinned(&keys.public_key().to_hex());
        let (in_use, origin) = svc.current_manifest().await.unwrap();
        assert_eq!((in_use.serial, origin.as_str()), (m.serial, "https://example.test/m.json"));
        assert_eq!(in_use.banned_keys, vec![banned], "read from the signed event, not the stripped copy");
        assert!(!svc.behind_applied().await.unwrap(), "nothing to ask for again");
        svc.shutdown().await;
    }

    /// The same trap, for `updates`, which this build carries without
    /// reading: a build before it kept the signed event as it came and
    /// wrote its own document without the field. What the shell is given is
    /// that event, so the entries are there from the first start of the
    /// build that reads them, at the serial already applied.
    #[tokio::test]
    async fn the_updates_an_older_build_did_not_know_reach_the_shell_from_the_event_it_kept() {
        let store = veydan_store().await;
        let keys = Keys::generate();
        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.serial += 1;
        m.updates = Some(serde_json::json!([{ "product": "space", "below": "5.3.0", "level": "block" }]));
        let signed = m.sign(&keys).unwrap();
        // What an older build wrote of it: its own struct, without the field.
        let mut older = serde_json::to_value(&m).unwrap();
        older.as_object_mut().unwrap().remove("updates");
        settings::set(&store, KEY_SIGNED, &signed).await.unwrap();
        settings::set(&store, KEY_JSON, &older.to_string()).await.unwrap();
        settings::set(&store, KEY_ORIGIN, "https://example.test/m.json").await.unwrap();
        settings::set(&store, KEY_SERIAL, &m.serial.to_string()).await.unwrap();

        let svc = RelayService::init(store.clone(), None).await.unwrap();
        svc.set_pinned(&keys.public_key().to_hex());
        let given = svc.manifest_in_use_signed().await.unwrap().expect("the signed event");
        assert_eq!(given, signed, "the event as it came");
        let read = Manifest::parse_signed(&given, Some(&keys.public_key().to_hex())).unwrap();
        assert_eq!(read.updates, m.updates);
        assert_eq!(svc.current_manifest().await.unwrap().0.updates, m.updates);
        svc.shutdown().await;
    }

    /// Every manifest applied and remembered moves the watch the shell's
    /// follower waits on, and the event in use is then the new one; the
    /// built-in manifest is given as none.
    #[tokio::test]
    async fn an_adopted_manifest_moves_the_watch_and_becomes_the_event_in_use() {
        let store = veydan_store().await;
        let svc = RelayService::init(store, None).await.unwrap();
        let mut watch = svc.watch_adopted();
        assert_eq!(svc.manifest_in_use_signed().await.unwrap(), None, "the built-in one");
        let before = *watch.borrow_and_update();

        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.serial += 1;
        m.updates = Some(serde_json::json!([{ "product": "chat", "below": "5.3.0", "level": "warn" }]));
        svc.adopt_for_test(&m, false).await.unwrap();
        assert!(watch.has_changed().unwrap());
        assert_ne!(*watch.borrow_and_update(), before);
        let given = svc.manifest_in_use_signed().await.unwrap().expect("the signed event");
        assert_eq!(Manifest::parse_signed(&given, None).unwrap().updates, m.updates);

        // A region switch applies the same manifest again: the watch moves, the event stays.
        svc.set_region("ru").await.unwrap();
        assert!(watch.has_changed().unwrap());
        assert_eq!(svc.manifest_in_use_signed().await.unwrap().as_deref(), Some(given.as_str()));
        svc.shutdown().await;
    }

    /// Every change of what the servers in use are, and of the signer,
    /// moves the generation the hosts of Veydan Cloud are kept by; what
    /// changes nothing of them leaves it.
    #[tokio::test]
    async fn the_generation_moves_with_every_change_of_the_servers_and_of_the_signer() {
        let store = veydan_store().await;
        let svc = RelayService::init(store, None).await.unwrap();
        let mut seen = svc.generation();
        let mut moved = |svc: &RelayService, what: &str| {
            let now = svc.generation();
            assert!(now > seen, "{what} moves the generation");
            seen = now;
        };

        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.serial += 1;
        svc.adopt_for_test(&m, false).await.unwrap();
        moved(&svc, "a manifest adopted");
        svc.set_region("ru").await.unwrap();
        moved(&svc, "the region");
        svc.set_servers_mode(ServersMode::Own).await.unwrap();
        moved(&svc, "the user's own servers");
        svc.set_servers_mode(ServersMode::Veydan).await.unwrap();
        moved(&svc, "the project's servers");
        svc.set_pinned(&Keys::generate().public_key().to_hex());
        moved(&svc, "the key of the manifest");
        svc.set_signer(Some(Keys::generate())).await.unwrap();
        moved(&svc, "another signer");

        assert!(svc.region().await.is_ok() && svc.servers_mode().await.is_ok());
        svc.current_manifest().await.unwrap();
        assert_eq!(svc.generation(), seen, "reading moves nothing");
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn apply_manifest_migrates_renames_and_keeps_user_rows_and_enabled_flags() {
        let store = veydan_store().await;
        let svc = RelayService::init(store.clone(), None).await.unwrap();
        // Above the built-in manifest, whatever its serial is: a change of
        // embedded.json is not a change of this test.
        let base = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap().serial + 1;
        svc.apply_manifest(
            &manifest(
                base,
                vec![
                    ("a", "wss://a1.example", "default"),
                    ("b", "wss://b.example", "default"),
                ],
            ),
            false,
        )
        .await
        .unwrap();
        svc.add_user("wss://mine.example", None).await.unwrap();
        svc.set_enabled("wss://a1.example", false).await.unwrap();

        // Rollback refused, same serial refused.
        assert!(svc
            .apply_manifest(&manifest(base, vec![]), false)
            .await
            .is_err());
        assert!(svc
            .apply_manifest(&manifest(base - 1, vec![]), false)
            .await
            .is_err());

        let ch = svc
            .apply_manifest(
                &manifest(
                    base + 1,
                    vec![
                        ("a", "wss://a2.example", "default"),
                        ("c", "wss://c.example", "default"),
                    ],
                ),
                false,
            )
            .await
            .unwrap();
        assert_eq!(ch.renamed.len(), 1);
        assert_eq!(ch.removed.len(), 1);
        assert_eq!(ch.added.len(), 1);

        let rows = svc.list().await.unwrap();
        let urls: Vec<_> = rows.iter().map(|r| r.url.as_str()).collect();
        assert!(urls.contains(&"wss://a2.example"), "renamed by id");
        assert!(!urls.contains(&"wss://a1.example"));
        assert!(!urls.contains(&"wss://b.example"), "removed");
        assert!(urls.contains(&"wss://c.example"), "added");
        assert!(urls.contains(&"wss://mine.example"), "user rows survive");
        let a2 = rows.iter().find(|r| r.url == "wss://a2.example").unwrap();
        assert!(!a2.enabled, "disabled flag survives the rename");
        assert_eq!(a2.relay_id.as_deref(), Some("a"));
        assert_eq!(svc.manifest_serial().await.unwrap(), Some(base + 1));
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn user_relays_add_remove_and_manifest_rows_are_protected() {
        let store = veydan_store().await;
        let svc = RelayService::init(store, None).await.unwrap();
        assert!(svc.add_user("https://nope", None).await.is_err());
        let v = svc
            .add_user("wss://mine.example/", Some("k1".into()))
            .await
            .unwrap();
        assert_eq!(v.url, "wss://mine.example");
        assert_eq!(v.source, "user");
        assert!(
            svc.add_user("wss://mine.example", None).await.is_err(),
            "duplicate"
        );
        let manifest_url = svc
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.source == "manifest")
            .unwrap()
            .url;
        assert!(svc.remove_user(&manifest_url).await.is_err());
        svc.remove_user("wss://mine.example").await.unwrap();
        assert!(svc
            .list()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url != "wss://mine.example"));
        svc.shutdown().await;
    }

    /// The home servers follow the relays of the home set: one row per
    /// relay url, made and dropped with it, the push mode the project's for
    /// a manifest relay; a relay of a private server makes none and keeps
    /// its server in the pool.
    #[tokio::test]
    async fn the_home_servers_follow_the_relays_of_the_home_set() {
        let store = veydan_store().await;
        let svc = RelayService::init(store.clone(), None).await.unwrap();
        let ids = |rows: Vec<servers::ServerRow>| rows.into_iter().map(|s| s.id).collect::<std::collections::BTreeSet<_>>();
        let relay_ids = |rows: Vec<RelayView>| rows.into_iter().map(|r| servers::id_of(&r.url)).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids(servers::home(&store).await.unwrap()), relay_ids(svc.list().await.unwrap()));
        assert!(servers::home(&store).await.unwrap().iter().all(|s| s.push_mode == servers::PUSH_VEYDAN && s.name.is_some()));

        svc.add_user("wss://mine.example", Some("k1".into())).await.unwrap();
        let mine = servers::by_relay_url(&store, "wss://mine.example").await.unwrap().unwrap();
        assert_eq!((mine.kind.as_str(), mine.push_mode.as_str(), mine.relay_key.as_deref()), (servers::KIND_HOME, servers::PUSH_OFF, Some("k1")));
        svc.set_enabled("wss://mine.example", false).await.unwrap();
        assert!(servers::by_relay_url(&store, "wss://mine.example").await.unwrap().is_some(), "a disabled relay is still mine");
        svc.remove_user("wss://mine.example").await.unwrap();
        assert!(servers::by_relay_url(&store, "wss://mine.example").await.unwrap().is_none());

        let private = servers::put(
            &store,
            &servers::ServerRow {
                id: String::new(),
                kind: servers::KIND_PRIVATE.into(),
                name: None,
                relay_url: "wss://private.example".into(),
                relay_key: Some("app".into()),
                media_url: None,
                call_node: None,
                push_mode: servers::PUSH_OFF.into(),
                source: None,
                added_at: 0,
                access: servers::ACCESS_OPEN.into(),
            },
        )
        .await
        .unwrap();
        repo::upsert(
            &store,
            &repo::RelayUpsert {
                url: "wss://private.example".into(),
                relay_id: None,
                source: "server".into(),
                regions: vec![],
                read: true,
                write: true,
                enabled: true,
                auth_type: Some("api_key".into()),
                auth_secret: Some("app".into()),
                server_id: Some(private.clone()),
            },
            true,
        )
        .await
        .unwrap();
        svc.reload().await.unwrap();
        assert_eq!(servers::get(&store, &private).await.unwrap().unwrap().kind, servers::KIND_PRIVATE, "stays private");
        assert!(!ids(servers::home(&store).await.unwrap()).contains(&private));
        let configured = svc.pool().await.configured();
        let of = |url: &str| configured.iter().find(|c| c.url.as_str() == url).unwrap().server_id.clone();
        assert_eq!(of("wss://private.example"), Some(private.clone()));
        assert!(configured.iter().filter(|c| c.url.as_str() != "wss://private.example").all(|c| c.server_id.is_none()));
        assert!(svc.enabled_of(None).await.unwrap().iter().all(|r| r.url != "wss://private.example"));
        assert_eq!(svc.enabled_of(Some(&private)).await.unwrap().len(), 1);
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn region_switch_and_silent_mode_persist() {
        let store = veydan_store().await;
        let svc = RelayService::init(store.clone(), None).await.unwrap();
        svc.set_region("ru").await.unwrap();
        assert_eq!(svc.region().await.unwrap(), "ru");
        assert!(svc.set_region("bad region!").await.is_err());
        svc.set_silent(true).await.unwrap();
        assert!(svc.is_silent().await.unwrap());
        assert!(svc.pool().await.is_silent());
        let info = svc.manifest_info().await.unwrap();
        assert!(info.silent_mode);
        assert_eq!(info.region, "ru");
        svc.shutdown().await;

        let again = RelayService::init(store, None).await.unwrap();
        assert!(
            again.pool().await.is_silent(),
            "silent mode survives restart"
        );
        again.shutdown().await;
    }
}
