// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Sync settings in `app_settings` and the storage adapter they describe.

use crate::Registry;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Sqlite};
use std::sync::{Arc, RwLock};
use veydan_core::{settings, AppError, BoxFuture, CmdResult};
use veydan_sync::storage_cloud::VaultTransport;
use veydan_sync::{
    CloudStorage, Engine, LargeFileConfig, LocalDir, Manifest, PeerHead, RequestSigner, S3Config,
    S3Storage, Storage, Vmk, WebDavConfig, WebDavStorage,
};
use zeroize::Zeroizing;

pub const DEFAULT_INTERVAL_SEC: u64 = 60;
/// The time (rfc3339) of the last cycle that read every log, applied all
/// it read and warned of nothing: the cycle that may collect the vault's
/// garbage. Written by the cycle alone, cleared with the binding. The clean
/// of a module that judges by what the last pull brought reads it.
pub const LAST_CLEAN_CYCLE_KEY: &str = "sync_last_clean_cycle";
/// The switch of the files of browser profiles: "0" off, anything else or
/// none on. Shared between the desktops (Space registers it as a setting,
/// platform-spec 9.5): a computer that joins takes the choice the others
/// made. A phone has no profiles and no settings table, and skips it.
pub const PROFILE_FILES_KEY: &str = "sync_profile_files";
const MIN_INTERVAL_SEC: u64 = 1;
const MAX_INTERVAL_SEC: u64 = 86400;
const MIB: u64 = 1024 * 1024;

/// Large-file transfer settings, device-local. Says nothing about when to use v2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeFileSettings {
    /// Chunk size for new files, 1..=64.
    pub chunk_mib: u32,
    /// Chunks in flight, 1..=8.
    pub parallelism: u32,
    /// Continue interrupted downloads from the staged prefix.
    pub resume: bool,
}

impl Default for LargeFileSettings {
    fn default() -> Self {
        let d = LargeFileConfig::default();
        Self {
            chunk_mib: (d.chunk_size / MIB) as u32,
            parallelism: d.parallelism as u32,
            resume: d.resume,
        }
    }
}

impl LargeFileSettings {
    /// Rust is the source of truth: reject out-of-range values instead of clamping silently.
    pub fn to_config(&self) -> CmdResult<LargeFileConfig> {
        let cfg = LargeFileConfig {
            chunk_size: self.chunk_mib as u64 * MIB,
            parallelism: self.parallelism as usize,
            resume: self.resume,
        };
        cfg.validate().map_err(AppError::other)?;
        Ok(cfg)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct S3Settings {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key: String,
    /// Never sent to the UI. On save: `None` keeps the stored key, `Some("")` clears it.
    #[serde(skip_serializing, default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub has_secret_key: bool,
    pub path_style: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebDavSettings {
    pub url: String,
    pub username: String,
    /// Same three-state rule as `S3Settings::secret_key`.
    #[serde(skip_serializing, default)]
    pub password: Option<String>,
    #[serde(default)]
    pub has_password: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    pub enabled: bool,
    /// "folder" | "s3" | "webdav"
    pub backend: String,
    pub folder_path: String,
    pub s3: S3Settings,
    pub webdav: WebDavSettings,
    pub interval_sec: u64,
    /// Replicate `firefox-profile/` directories (cookies, sessions, history).
    #[serde(default = "default_true")]
    pub profile_files: bool,
    /// How this device is shown to others (lease badge).
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub large_files: LargeFileSettings,
    /// The hosts of the backend `cloud` (`sync_cloud_hosts`): written by the
    /// module `cloud` from `storage[]` of the manifest, never by the form.
    #[serde(skip)]
    pub cloud_hosts: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            // Mobile has no shared folder and no Firefox profiles to replicate.
            backend: if cfg!(mobile) { "s3" } else { "folder" }.into(),
            folder_path: String::new(),
            s3: S3Settings::default(),
            webdav: WebDavSettings::default(),
            interval_sec: DEFAULT_INTERVAL_SEC,
            profile_files: cfg!(desktop),
            device_name: String::new(),
            large_files: LargeFileSettings::default(),
            cloud_hosts: Vec::new(),
        }
    }
}

/// The name the OS gives the device, or nothing usable (the caller falls
/// back to the device id). A phone has no hostname of its own — Android
/// answers `localhost` on every device —, so there the model is the name.
#[cfg(not(target_os = "ios"))]
fn default_device_name() -> String {
    let host = usable_hostname(&gethostname::gethostname().to_string_lossy());
    #[cfg(target_os = "android")]
    let host = if host.is_empty() {
        android_model()
    } else {
        host
    };
    host
}

/// The model of the iPhone. Its hostname is not even asked: iOS answers
/// `localhost` or a name of the local network that changes (and the name
/// the user gave the phone, `UIDevice.name`, is a bare `iPhone` to an app
/// since iOS 16).
#[cfg(target_os = "ios")]
fn default_device_name() -> String {
    ios_model(sysctl_string("hw.machine").as_deref())
}

/// The model of an iPhone or an iPad as `hw.machine` tells it
/// (`iPhone15,2`); `iPhone` when it tells nothing of the kind: the
/// simulator answers the processor of the computer (`arm64`).
#[cfg(any(target_os = "ios", test))]
fn ios_model(machine: Option<&str>) -> String {
    match machine.map(str::trim) {
        Some(m) if m.starts_with("iP") && m.contains(',') => m.to_string(),
        _ => "iPhone".to_string(),
    }
}

/// A string value of `sysctlbyname`, `None` when the system has none.
#[cfg(target_os = "ios")]
fn sysctl_string(name: &str) -> Option<String> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut buf = [0u8; 256];
    let mut len = buf.len();
    // SAFETY: `buf` holds `len` bytes, `sysctlbyname` writes at most that
    // many and says how many in `len`; no new value is set.
    let rc = unsafe {
        libc::sysctlbyname(name.as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0)
    };
    if rc != 0 {
        return None;
    }
    let text = &buf[..len.min(buf.len())];
    let text = text.split(|b| *b == 0).next().unwrap_or_default();
    Some(String::from_utf8_lossy(text).into_owned())
}

/// A hostname that tells devices apart: `localhost` does not.
#[cfg_attr(target_os = "ios", allow(dead_code))]
fn usable_hostname(raw: &str) -> String {
    let name = raw.trim();
    if name.eq_ignore_ascii_case("localhost") || name.eq_ignore_ascii_case("localhost.localdomain")
    {
        return String::new();
    }
    name.to_string()
}

/// `Build.MODEL` as the system property an app may read, e.g. `Pixel 8`.
#[cfg(target_os = "android")]
fn android_model() -> String {
    std::process::Command::new("getprop")
        .arg("ro.product.model")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| "Android".to_string())
}

/// Identity of the vault this device joined. Absent until create/join.
#[derive(Debug, Clone)]
pub struct VaultBinding {
    pub vault_id: String,
    pub vmk_b64: String,
}

async fn get_or_empty(db: &Pool<Sqlite>, key: &str) -> String {
    settings::get(db, key).await.unwrap_or_default()
}

pub async fn load_config(db: &Pool<Sqlite>) -> SyncConfig {
    let d = SyncConfig::default();
    let s3_secret = get_or_empty(db, "sync_s3_secret_key").await;
    let webdav_password = get_or_empty(db, "sync_webdav_password").await;
    SyncConfig {
        enabled: settings::get(db, "sync_enabled").await.as_deref() == Some("1"),
        backend: settings::get(db, "sync_backend").await.unwrap_or(d.backend),
        folder_path: get_or_empty(db, "sync_folder_path").await,
        s3: S3Settings {
            endpoint: get_or_empty(db, "sync_s3_endpoint").await,
            region: get_or_empty(db, "sync_s3_region").await,
            bucket: get_or_empty(db, "sync_s3_bucket").await,
            prefix: get_or_empty(db, "sync_s3_prefix").await,
            access_key: get_or_empty(db, "sync_s3_access_key").await,
            has_secret_key: !s3_secret.is_empty(),
            secret_key: Some(s3_secret),
            path_style: settings::get(db, "sync_s3_path_style").await.as_deref() == Some("1"),
        },
        webdav: WebDavSettings {
            url: get_or_empty(db, "sync_webdav_url").await,
            username: get_or_empty(db, "sync_webdav_username").await,
            has_password: !webdav_password.is_empty(),
            password: Some(webdav_password),
        },
        interval_sec: settings::get(db, "sync_interval_sec")
            .await
            .and_then(|v| v.parse().ok())
            .unwrap_or(d.interval_sec),
        profile_files: cfg!(desktop)
            && settings::get(db, PROFILE_FILES_KEY).await.as_deref() != Some("0"),
        device_name: device_name(db).await,
        large_files: LargeFileSettings {
            chunk_mib: settings::get(db, "sync_lf_chunk_mib")
                .await
                .and_then(|v| v.parse().ok())
                .unwrap_or(d.large_files.chunk_mib),
            parallelism: settings::get(db, "sync_lf_parallelism")
                .await
                .and_then(|v| v.parse().ok())
                .unwrap_or(d.large_files.parallelism),
            resume: settings::get(db, "sync_lf_resume").await.as_deref() != Some("0"),
        },
        cloud_hosts: load_cloud_hosts(db).await,
    }
}

/// Name shown to other devices; falls back to the hostname, then the device id.
pub async fn device_name(db: &Pool<Sqlite>) -> String {
    if let Some(n) = settings::get(db, "sync_device_name")
        .await
        .filter(|s| !s.trim().is_empty())
    {
        return n;
    }
    let host = default_device_name();
    if !host.is_empty() {
        return host;
    }
    device_id(db).await.unwrap_or_default()
}

pub async fn save_config(db: &Pool<Sqlite>, cfg: &SyncConfig) -> CmdResult<()> {
    cfg.large_files.to_config()?;
    settings::set(db, "sync_enabled", if cfg.enabled { "1" } else { "0" }).await?;
    settings::set(db, "sync_backend", &cfg.backend).await?;
    settings::set(db, "sync_folder_path", &cfg.folder_path).await?;
    settings::set(db, "sync_s3_endpoint", &cfg.s3.endpoint).await?;
    settings::set(db, "sync_s3_region", &cfg.s3.region).await?;
    settings::set(db, "sync_s3_bucket", &cfg.s3.bucket).await?;
    settings::set(db, "sync_s3_prefix", &cfg.s3.prefix).await?;
    settings::set(db, "sync_s3_access_key", &cfg.s3.access_key).await?;
    if let Some(v) = cfg.s3.secret_key.as_deref() {
        settings::set(db, "sync_s3_secret_key", v).await?;
    }
    settings::set(
        db,
        "sync_s3_path_style",
        if cfg.s3.path_style { "1" } else { "0" },
    )
    .await?;
    settings::set(db, "sync_webdav_url", &cfg.webdav.url).await?;
    settings::set(db, "sync_webdav_username", &cfg.webdav.username).await?;
    if let Some(v) = cfg.webdav.password.as_deref() {
        settings::set(db, "sync_webdav_password", v).await?;
    }
    let interval = cfg.interval_sec.clamp(MIN_INTERVAL_SEC, MAX_INTERVAL_SEC);
    settings::set(db, "sync_interval_sec", &interval.to_string()).await?;
    settings::set(
        db,
        PROFILE_FILES_KEY,
        if cfg.profile_files { "1" } else { "0" },
    )
    .await?;
    settings::set(db, "sync_device_name", cfg.device_name.trim()).await?;
    settings::set(
        db,
        "sync_lf_chunk_mib",
        &cfg.large_files.chunk_mib.to_string(),
    )
    .await?;
    settings::set(
        db,
        "sync_lf_parallelism",
        &cfg.large_files.parallelism.to_string(),
    )
    .await?;
    settings::set(
        db,
        "sync_lf_resume",
        if cfg.large_files.resume { "1" } else { "0" },
    )
    .await?;
    // Where the vault lives may have changed: the escrow carries it.
    binding_changed();
    Ok(())
}

/// Stable per-install device id, created on first use.
pub async fn device_id(db: &Pool<Sqlite>) -> CmdResult<String> {
    if let Some(id) = settings::get(db, "sync_device_id")
        .await
        .filter(|s| !s.is_empty())
    {
        return Ok(id);
    }
    let id = veydan_sync::random_hex(8);
    settings::set(db, "sync_device_id", &id).await?;
    Ok(id)
}

pub async fn load_binding(db: &Pool<Sqlite>) -> Option<VaultBinding> {
    let vault_id = settings::get(db, "sync_vault_id")
        .await
        .filter(|s| !s.is_empty())?;
    let vmk_b64 = settings::get(db, "sync_vault_key")
        .await
        .filter(|s| !s.is_empty())?;
    Some(VaultBinding { vault_id, vmk_b64 })
}

/// Binds the device to the vault `b`. Refused with [`WORD_ROLLED_BACK`]
/// for a vault this device knows to have a successor ([`VaultPast`]): a
/// device only moves forward, whatever brought the id (a join, a link, the
/// twelve words). The folder of another vault is forgotten: the device
/// finds the one of this vault by the pointer (`join::locate`).
pub async fn save_binding(db: &Pool<Sqlite>, b: &VaultBinding) -> CmdResult<()> {
    let mut past = load_past(db).await;
    past.refuse_superseded(&b.vault_id)?;
    let was = settings::get(db, "sync_vault_id").await.unwrap_or_default();
    if was != b.vault_id {
        settings::delete(db, VAULT_ROOT_KEY).await?;
    }
    // The mark of a join under the passphrase of before is of its vault
    // alone: a join that failed after it leaves it, and a binding of
    // another vault ends it (internal/cloud-recovery.md 14.2, seventh
    // review, F6).
    if let Some(mark) = settings::get(db, PQ_UNVERIFIED_KEY).await {
        let of = serde_json::from_str::<serde_json::Value>(&mark).ok();
        if of.as_ref().and_then(|m| m["vault_id"].as_str()) != Some(b.vault_id.as_str()) {
            settings::delete(db, PQ_UNVERIFIED_KEY).await?;
        }
    }
    if past.bind(&b.vault_id) {
        save_past(db, &past).await?;
    }
    settings::set(db, "sync_vault_id", &b.vault_id).await?;
    settings::set(db, "sync_vault_key", &b.vmk_b64).await?;
    binding_changed();
    Ok(())
}

/// The folder of the storage the vault of the binding lives in: the id of
/// its catalogue (`v2-<id>/`, internal/cloud-recovery.md 14.3), empty for a
/// vault at the root. The device finds it by the pointer and keeps it
/// here; no binding carries it.
pub const VAULT_ROOT_KEY: &str = "sync_vault_root";

pub async fn load_root(db: &Pool<Sqlite>) -> String {
    settings::get(db, VAULT_ROOT_KEY).await.unwrap_or_default()
}

pub async fn save_root(db: &Pool<Sqlite>, root: &str) -> CmdResult<()> {
    if root.is_empty() {
        settings::delete(db, VAULT_ROOT_KEY).await
    } else {
        settings::set(db, VAULT_ROOT_KEY, root).await
    }
}

/// `storage` seen from the catalogue `root`; itself when `root` is empty.
pub fn rooted(storage: Box<dyn Storage>, root: &str) -> CmdResult<Box<dyn Storage>> {
    if root.is_empty() {
        return Ok(storage);
    }
    let folder = veydan_sync::rooted::catalogue_of(root);
    Ok(Box::new(veydan_sync::Rooted::new(Arc::from(storage), &folder).map_err(AppError::other)?))
}

/// The storage of the config, seen from where the vault of the binding
/// lives in it.
pub async fn bound_storage(db: &Pool<Sqlite>, cfg: &SyncConfig) -> CmdResult<Box<dyn Storage>> {
    rooted(build_storage(cfg)?, &load_root(db).await)
}

/// The refusal to go to a vault that is behind this device: one it was
/// bound to before, an ancestor of one, or one whose claim to be the
/// successor does not hold (internal/cloud-recovery.md 14.3, «только
/// вперёд»). Nothing is written anywhere; the binding stays.
pub const WORD_ROLLED_BACK: &str = "vault_rolled_back";
/// The word of a successor whose read stops at a broken file of a log: the
/// device does not move until it reads whole (the rows hidden past the
/// break would go again with new clocks), and asks again at its next cycle.
pub const WORD_SUCCESSOR_UNREAD: &str = "vault_successor_unread";
/// The successor has not read whole for 5 cycles or 10 minutes: the device
/// stays where it is, with what it changed, and reads the successor again
/// once a day (14.3, fourth review, finding 7).
pub const WORD_SUCCESSOR_BROKEN: &str = "vault_successor_broken";

/// Where [`VaultPast`] is kept. No unbind and no leave clears it.
pub const VAULT_PAST_KEY: &str = "sync_vault_past";

/// What this device remembers of the vaults behind it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPast {
    /// Every vault the device was bound to, the one of now among them.
    #[serde(default)]
    pub bound: Vec<String>,
    /// The vaults it knows to have a successor: those it moved from and
    /// the ancestors named by the origins it accepted.
    #[serde(default)]
    pub superseded: Vec<String>,
    /// How many times each vault it moved to had been made anew.
    #[serde(default)]
    pub moves: std::collections::BTreeMap<String, u32>,
}

impl VaultPast {
    fn bind(&mut self, vault_id: &str) -> bool {
        if self.bound.iter().any(|v| v == vault_id) {
            return false;
        }
        self.bound.push(vault_id.to_string());
        true
    }

    /// Refuses a vault known to have a successor.
    pub fn refuse_superseded(&self, vault_id: &str) -> CmdResult<()> {
        if self.superseded.iter().any(|v| v == vault_id) {
            return Err(AppError::other(WORD_ROLLED_BACK));
        }
        Ok(())
    }

    /// May the device bound to `current` move to `next`, whose accepted
    /// origin names `ancestors` and `moves`? Only forward: `next` is none
    /// of the vaults behind the device, `current` is among its ancestors,
    /// and it was made anew more times than `current`.
    pub fn refuse_backward(&self, current: &str, next: &str, ancestors: &[String], moves: u32) -> CmdResult<()> {
        let behind = self.bound.iter().chain(&self.superseded).any(|v| v == next);
        let follows = ancestors.iter().any(|a| a == current);
        let counted = usize::try_from(moves).is_ok_and(|n| n == ancestors.len());
        let further = moves > self.moves.get(current).copied().unwrap_or(0);
        if behind || !follows || !counted || !further || next == current {
            return Err(AppError::other(WORD_ROLLED_BACK));
        }
        Ok(())
    }

    /// The device moved from `current` to `next`.
    pub fn moved(&mut self, current: &str, next: &str, ancestors: &[String], moves: u32) {
        self.bind(next);
        for old in std::iter::once(current).chain(ancestors.iter().map(String::as_str)) {
            if !self.superseded.iter().any(|v| v == old) {
                self.superseded.push(old.to_string());
            }
        }
        self.moves.insert(next.to_string(), moves);
    }
}

pub async fn load_past(db: &Pool<Sqlite>) -> VaultPast {
    settings::get_json(db, VAULT_PAST_KEY).await.unwrap_or_default()
}

pub(crate) async fn save_past(db: &Pool<Sqlite>, past: &VaultPast) -> CmdResult<()> {
    let json = serde_json::to_string(past).map_err(AppError::other)?;
    settings::set(db, VAULT_PAST_KEY, &json).await
}

/// A restore or a link gave this device the vault `given`, and it took the
/// successor `next` of it (third review, D1): the device stands as one
/// that moved from `given`, so a later try of the same restore knows its
/// vault, and nothing behind it is taken again.
pub async fn took_successor(db: &Pool<Sqlite>, given: &str, next: &str, ancestors: &[String], moves: u32) -> CmdResult<()> {
    let mut past = load_past(db).await;
    past.moved(given, next, ancestors, moves);
    save_past(db, &past).await
}

/// The vaults `ids` have a successor for this device: the ancestors an
/// origin it accepted under a seal names (third review, minors). A root
/// that points back to one of them is a rollback from then on.
pub async fn note_superseded(db: &Pool<Sqlite>, ids: &[String]) -> CmdResult<()> {
    let mut past = load_past(db).await;
    let before = past.superseded.len();
    for id in ids {
        if !past.superseded.iter().any(|v| v == id) {
            past.superseded.push(id.clone());
        }
    }
    match past.superseded.len() == before {
        true => Ok(()),
        false => save_past(db, &past).await,
    }
}

/// The vault this device was bound to when its cycle last found the root
/// pointing to a vault made anew from it (third review, D1): an escrow
/// written by it from then on would name a vault the account left, over
/// the one a device that moved wrote; it writes none until it moves.
pub const POINTED_AWAY_KEY: &str = "sync_pointed_away";

/// Who hears that the binding of this device to a vault was saved or
/// cleared, or that the settings of sync — where the vault lives — were
/// saved: the module `cloud` writes its escrow again (cloud-recovery.md
/// §4). The listener returns at once; the work is its own.
pub type BindingListener = Arc<dyn Fn() + Send + Sync>;

fn binding_slot() -> &'static RwLock<Vec<BindingListener>> {
    static SLOT: RwLock<Vec<BindingListener>> = RwLock::new(Vec::new());
    &SLOT
}

/// Called in the setup of a module; every listener hears every change.
pub fn on_binding_changed(listener: BindingListener) {
    binding_slot()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push(listener);
}

pub(crate) fn binding_changed() {
    let listeners = binding_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for listener in listeners {
        listener();
    }
}

/// The ids this install wrote its log under before a rotation, oldest first.
/// Their logs are read as any other device's; a handler tells its own ops
/// from before the rotation by them (a lease it moved to the new id).
pub const FORMER_DEVICES_KEY: &str = "sync_former_devices";

pub async fn former_device_ids(db: &Pool<Sqlite>) -> Vec<String> {
    settings::get_json(db, FORMER_DEVICES_KEY)
        .await
        .unwrap_or_default()
}

/// Start a fresh device log: new id, empty own chain, no push to replay.
/// Peer heads, entity states and the HLC stay so remote ops are still applied
/// idempotently. What the handlers hold under the old id moves to the new one
/// in the same transaction (`Handler::device_rotated`). `old_head` is where
/// the storage confirms the old log as this device knows it: its peer head
/// is set there, so the old log is read as another device's from that point
/// on, not from its start again (audit A2-20); none reads it from the start.
pub async fn rotate_device_id(
    db: &Pool<Sqlite>,
    registry: &Registry,
    old_head: Option<PeerHead>,
) -> CmdResult<()> {
    let old = settings::get(db, "sync_device_id")
        .await
        .filter(|s| !s.is_empty());
    let new = veydan_sync::random_hex(8);
    let mut tx = db.begin().await.map_err(AppError::db)?;
    settings::set(&mut *tx, "sync_device_id", &new).await?;
    for key in [
        "sync_own_seq",
        "sync_own_head",
        crate::state::OWN_PENDING_KEY,
    ] {
        settings::delete(&mut *tx, key).await?;
    }
    if let Some(old) = old {
        let mut former: Vec<String> = settings::get_json(&mut *tx, FORMER_DEVICES_KEY)
            .await
            .unwrap_or_default();
        if !former.contains(&old) {
            former.push(old.clone());
        }
        settings::set_json(&mut *tx, FORMER_DEVICES_KEY, &former).await?;
        if let Some(head) = old_head.filter(|h| h.seq > 0) {
            sqlx::query(
                "INSERT INTO sync_peers (device_id, seq, head_hash) VALUES (?, ?, ?)
                 ON CONFLICT(device_id) DO UPDATE SET seq = excluded.seq, head_hash = excluded.head_hash",
            )
            .bind(&old)
            .bind(head.seq as i64)
            .bind(&head.hash)
            .execute(&mut *tx)
            .await
            .map_err(AppError::db)?;
        }
        registry.device_rotated(&mut tx, &old, &new).await?;
    }
    tx.commit().await.map_err(AppError::db)
}

/// Detect a database that was restored or copied from another install and
/// rotate the device id so two installs never write to the same log.
/// `data_dir/install.id` is outside the backup set; `sync_install_id` travels with the DB.
pub async fn check_install_marker(
    db: &Pool<Sqlite>,
    data_dir: &std::path::Path,
    registry: &Registry,
) -> CmdResult<()> {
    let marker_path = data_dir.join("install.id");
    let marker = match std::fs::read_to_string(&marker_path) {
        Ok(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            let id = veydan_sync::random_hex(16);
            std::fs::write(&marker_path, &id).map_err(AppError::io)?;
            id
        }
    };
    match settings::get(db, "sync_install_id").await {
        Some(stored) if stored == marker => Ok(()),
        Some(_) => {
            rotate_device_id(db, registry, None).await?;
            settings::set(db, "sync_install_id", &marker).await
        }
        None => settings::set(db, "sync_install_id", &marker).await,
    }
}

/// Set by a join that did not read the vault, which is one of a device with
/// no password vault key row. While it is set the device publishes no key row
/// it has made since: the vault may hold one, and the newer row would take its
/// place on every device. `join::settle_join_key` ends the wait.
pub const JOIN_PENDING: &str = "sync_join_pending";

/// Forget the binding and what was learnt under it, the ops the tables of
/// `registry` hold for rows that are not here among it.
pub async fn clear_binding(db: &Pool<Sqlite>, registry: &Registry) -> CmdResult<()> {
    let keys = [
        "sync_vault_id",
        "sync_vault_key",
        VAULT_ROOT_KEY,
        "sync_device_id",
        "sync_own_seq",
        "sync_own_head",
        crate::state::OWN_PENDING_KEY,
        FORMER_DEVICES_KEY,
        crate::gc::MISSING_KEY,
        // `sync_hlc` is kept: a clock reset would break LWW against existing ops.
        "sync_last_run",
        LAST_CLEAN_CYCLE_KEY,
        "sync_last_started",
        "sync_last_error",
        "sync_last_warning",
        "sync_last_applied",
        "sync_devices",
        crate::devices::FORGOT_KEY,
        crate::devices::CARD_KEY,
        crate::devices::READS_KEY,
        crate::devices::WORDS_SHARED_KEY,
        "sync_gc_last",
        "sync_gc_blobs_total",
        "sync_gc_removed",
        "sync_gc_lf_total",
        "sync_gc_lf_removed",
        JOIN_PENDING,
        VAULT_ACCOUNT_KEY,
        crate::join::FRESH_BINDING,
        crate::state::REREAD_KEY,
        crate::state::REREAD_PEERS_KEY,
        crate::state::REREAD_STUCK_KEY,
        crate::state::QUIET_REREAD_KEY,
        crate::state::QUIET_WAIT_KEY,
        crate::rows::TWINS_KEY,
    ];
    for key in keys.into_iter().chain(registry.hold_keys()) {
        settings::delete(db, key).await?;
    }
    binding_changed();
    Ok(())
}

// ── The backend `cloud` (internal/vcloud-plan.md 4.8, spec/vstore.md §14) ──

/// The value of `sync_backend` for Veydan Cloud.
pub const CLOUD_BACKEND: &str = "cloud";
/// The account (its public key, hex) the binding to a vault of Veydan
/// Cloud was made for, or last found to be of: written by a create, a
/// join and every cycle whose storage holds the vault of the binding,
/// cleared with the binding (`crate::switch`, platform-spec 9.9).
pub const VAULT_ACCOUNT_KEY: &str = "sync_vault_account";

/// The identity that signs the requests of the backend `cloud` now, as the
/// module tells it ([`CloudCredentials::account`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Its public key, 64 hex.
    pub pubkey: String,
    /// When it was put on this device, unix seconds; none when the module
    /// cannot tell.
    pub since: Option<i64>,
}
/// The mark the module `cloud` keeps of a vault joined under the
/// passphrase of before while the relays were silent (14.2). A join
/// writes it before the binding; a leave and a move to the successor wipe
/// it here, nothing else of sync does (sixth review, 1).
pub const PQ_UNVERIFIED_KEY: &str = "cloud_vault_pq_unverified";
/// The `public_url`s of `storage[]`, a JSON array in the order to try them.
pub const CLOUD_HOSTS_KEY: &str = "sync_cloud_hosts";

/// What the backend `cloud` takes from the module `cloud`: the signature of
/// the identity and the passphrase of the vault derived from it. The module
/// registers it with [`register_sync_cloud_credentials`]; sync knows neither
/// the messenger nor the recovery crate.
pub trait CloudCredentials: Send + Sync {
    /// Signs the requests of the storage with the identity (NIP-98).
    fn signer(&self) -> Arc<dyn RequestSigner>;
    /// Writes the hosts of `storage[]` of the manifest in use to
    /// [`CLOUD_HOSTS_KEY`]; none when the servers are not the project's.
    fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>>;
    /// The passphrase of the vault: base64 of HKDF of the nsec (plan 4.8),
    /// the same on every device of the identity.
    fn passphrase(&self) -> BoxFuture<'_, CmdResult<Zeroizing<String>>>;
    /// The way of the requests to the hosts (the messenger's, with its
    /// bridges); none sends them directly.
    fn transport(&self) -> Option<Arc<dyn VaultTransport>> {
        None
    }
    /// Why no host is known, in the module's words, after a refresh that
    /// found none (own servers, no `storage[]` for the region).
    fn why_no_host(&self) -> Option<String> {
        None
    }
    /// Why the identity cannot sign yet, in the module's words (the
    /// messenger starting, switched off, failed to start): the cycles wait
    /// until none, and the first goes as soon as there is none.
    fn waiting(&self) -> Option<String> {
        None
    }
    /// The identity that signs now: whose the storage of the backend is
    /// (`crate::switch`). None without an identity, or from a module that
    /// cannot tell: then no switch of the account is made.
    fn account(&self) -> BoxFuture<'_, Option<Account>> {
        Box::pin(async { None })
    }
    /// Another account takes this device (`crate::switch::forget`, step 1
    /// of a switch, platform-spec 9.9, D5): the module forgets everything
    /// it keeps of the account before — its Recovery Key and the state of
    /// its escrow, its trusted people and the shares it keeps for others,
    /// its account of Veydan Cloud — before the lock of that account goes.
    /// Nothing of it may name the account of now: an escrow of the next
    /// identity written under the words of the one before. An error ends
    /// the switch as any failure of the forget does: the next cycle tries
    /// again. The default forgets nothing.
    fn forget_account(&self) -> BoxFuture<'_, CmdResult<()>> {
        Box::pin(async { Ok(()) })
    }
    /// The master key of the vault whose manifest was read from `storage`
    /// (a join): the module tries every passphrase the identity gives for
    /// it and answers in its own words when none opens
    /// (internal/cloud-recovery.md 14.2). Nothing is written. `ask` says
    /// where the manifest was found and what the person allowed. The
    /// default is the one passphrase of [`Self::passphrase`].
    fn unlock<'a>(
        &'a self,
        storage: &'a dyn Storage,
        manifest: &'a Manifest,
        ask: Ask,
    ) -> BoxFuture<'a, CmdResult<Vmk>> {
        let _ = (storage, ask);
        Box::pin(async move {
            let passphrase = self.passphrase().await?;
            let (_, vmk) = Engine::unlock_any(manifest, vec![passphrase])
                .await
                .map_err(AppError::other)?;
            Ok(vmk)
        })
    }
    /// The key of the vault `manifest` names, found in the catalogue the
    /// root points to (`storage` is that catalogue), when it is the
    /// successor of the vault `from` this device is bound to: the module
    /// opens it, reads its origin and checks the seal of the secret of the
    /// account on it (14.3). The caller checks that the device only moves
    /// forward. The default refuses: without a module nothing vouches for
    /// a successor.
    fn successor<'a>(
        &'a self,
        storage: &'a dyn Storage,
        manifest: &'a Manifest,
        from: &'a str,
    ) -> BoxFuture<'a, CmdResult<Successor>> {
        let _ = (storage, manifest, from);
        Box::pin(async move { Err(AppError::other(WORD_ROLLED_BACK)) })
    }
    /// What makes the manifest of a new vault of the identity, or the
    /// refusal of the module to make one (14.4). The default wraps under
    /// [`Self::passphrase`].
    fn new_vault(&self) -> BoxFuture<'_, CmdResult<VaultMaker>> {
        Box::pin(async move {
            let passphrase = self.passphrase().await?;
            let make: VaultMaker = Box::new(move || Manifest::create(&passphrase));
            Ok(make)
        })
    }
    /// Before a cycle of the vault `vault_id` this device is bound to: the
    /// module refuses it in its words — the cycle then neither reads nor
    /// writes, and what was changed here stays here — or lets it go
    /// (internal/cloud-recovery.md 14.2, fourth review, C3). `storage` is
    /// where the vault lives, its manifest at the top; `ask`: the relays
    /// may be asked (the cycle), else only what is kept counts (every other
    /// reader, sixth review, 3). The default lets it go.
    fn check_bound<'a>(
        &'a self,
        vault_id: &'a str,
        storage: &'a dyn Storage,
        ask: bool,
    ) -> BoxFuture<'a, CmdResult<()>> {
        let _ = (vault_id, storage, ask);
        Box::pin(async { Ok(()) })
    }
}

/// [`CloudCredentials::check_bound`] on the backend `cloud`; nothing on
/// another backend or without a module.
pub async fn cloud_check_bound(
    db: &Pool<Sqlite>,
    vault_id: &str,
    storage: &dyn Storage,
    ask: bool,
) -> CmdResult<()> {
    if !on_cloud(db).await {
        return Ok(());
    }
    match sync_cloud_credentials() {
        Some(module) => module.check_bound(vault_id, storage, ask).await,
        None => Ok(()),
    }
}

/// Makes the manifest of a new vault and its master key, off the runtime
/// (`Engine::create_with`).
pub type VaultMaker = Box<dyn FnOnce() -> veydan_sync::Result<(Manifest, Vmk)> + Send>;

/// How a join asks the module for the key of a manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ask {
    /// The manifest lies in a catalogue the root points to: a vault made
    /// under a passphrase of the second kind, never tried with the first.
    pub catalogue: bool,
    /// The person said to join a vault that opens only by the passphrase
    /// of the first kind although the account has a key record
    /// (`vault_downgraded`, 14.2): the sha256 of the manifest they were
    /// shown (`refused_manifest` of the status of the vault). A word for
    /// one manifest is no word for another put there since (third review,
    /// minors).
    pub accept_v1: Option<[u8; 32]>,
}

/// The word `accept_v1` of a command: 64 hex characters, the sha256 of
/// the manifest the person was shown.
pub fn accepted_manifest(word: Option<&str>) -> CmdResult<Option<[u8; 32]>> {
    let Some(word) = word else { return Ok(None) };
    let bytes = word.as_bytes();
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; 32];
    if bytes.len() != 64 {
        return Err(AppError::other("accept_v1: the sha256 of the manifest shown, 64 hex characters"));
    }
    for (i, pair) in bytes.chunks(2).enumerate() {
        match (nibble(pair[0]), nibble(pair[1])) {
            (Some(hi), Some(lo)) => out[i] = hi << 4 | lo,
            _ => return Err(AppError::other("accept_v1: the sha256 of the manifest shown, 64 hex characters")),
        }
    }
    Ok(Some(out))
}

/// What the module answers for a successor it vouches for.
pub struct Successor {
    pub vmk: Vmk,
    /// The vaults the successor was carried over from, the nearest first.
    pub ancestors: Vec<String>,
    /// How many times it was made anew.
    pub moves: u32,
}

/// What opens or makes the vault of a join or a create: the passphrase a
/// person typed, or, on the backend `cloud`, the module that derives it
/// from the identity.
pub enum VaultOpener {
    Typed(Zeroizing<String>),
    Cloud(Arc<dyn CloudCredentials>, Ask),
}

/// The credentials of the process: one app, one module `cloud`.
fn cloud_slot() -> &'static RwLock<Option<Arc<dyn CloudCredentials>>> {
    static SLOT: RwLock<Option<Arc<dyn CloudCredentials>>> = RwLock::new(None);
    &SLOT
}

/// Called by the setup of the module `cloud`; a later call replaces it.
pub fn register_sync_cloud_credentials(credentials: Arc<dyn CloudCredentials>) {
    *cloud_slot().write().unwrap_or_else(|e| e.into_inner()) = Some(credentials);
}

/// The tests that register credentials take turns, and leave the slot of
/// the process empty as they found it.
#[cfg(test)]
pub(crate) static CLOUD_SLOT_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) fn unregister_sync_cloud_credentials() {
    *cloud_slot().write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The credentials of the backend `cloud`, when the product has the module.
pub fn sync_cloud_credentials() -> Option<Arc<dyn CloudCredentials>> {
    cloud_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn no_cloud() -> AppError {
    AppError::other("Veydan Cloud is not available in this app")
}

/// The hosts the module `cloud` wrote; a value that does not read is none.
pub async fn load_cloud_hosts(db: &Pool<Sqlite>) -> Vec<String> {
    settings::get(db, CLOUD_HOSTS_KEY)
        .await
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default()
}

/// Keeps the hosts of `storage[]`; returns whether they changed.
pub async fn save_cloud_hosts(db: &Pool<Sqlite>, hosts: &[String]) -> CmdResult<bool> {
    if load_cloud_hosts(db).await == hosts {
        return Ok(false);
    }
    let json = serde_json::to_string(hosts).map_err(AppError::other)?;
    settings::set(db, CLOUD_HOSTS_KEY, &json).await?;
    Ok(true)
}

/// What opens or makes the vault of a create or a join: the passphrase
/// the user typed, or, on the backend `cloud`, the module, which derives
/// it from the identity (whatever was typed). The hosts are refreshed
/// first, so the storage built after it goes where the manifest says.
pub async fn vault_opener(db: &Pool<Sqlite>, typed: String) -> CmdResult<VaultOpener> {
    vault_opener_with(db, typed, Ask::default()).await
}

/// [`vault_opener`] with what the person allowed the join.
pub async fn vault_opener_with(db: &Pool<Sqlite>, typed: String, ask: Ask) -> CmdResult<VaultOpener> {
    if !on_cloud(db).await {
        return Ok(VaultOpener::Typed(Zeroizing::new(typed)));
    }
    let credentials = sync_cloud_credentials().ok_or_else(no_cloud)?;
    credentials.refresh_hosts().await?;
    Ok(VaultOpener::Cloud(credentials, ask))
}

/// Why the cycles of the backend `cloud` wait: the module's
/// [`CloudCredentials::waiting`]; nothing on another backend.
pub async fn cloud_waiting(db: &Pool<Sqlite>) -> Option<String> {
    if !on_cloud(db).await {
        return None;
    }
    sync_cloud_credentials()?.waiting()
}

/// Whether the configured backend is `cloud`.
pub async fn on_cloud(db: &Pool<Sqlite>) -> bool {
    settings::get(db, "sync_backend").await.as_deref() == Some(CLOUD_BACKEND)
}

/// On the backend `cloud`, the hosts of the manifest in use before the
/// storage is built (a probe); nothing on another backend.
pub async fn refresh_cloud_hosts(db: &Pool<Sqlite>) -> CmdResult<()> {
    if !on_cloud(db).await {
        return Ok(());
    }
    sync_cloud_credentials()
        .ok_or_else(no_cloud)?
        .refresh_hosts()
        .await
}

/// A config as the form sends it, made whole. The form carries no secret it
/// did not change and never the hosts of the backend `cloud`: both are what
/// is stored, the hosts refreshed first as before a probe. For a storage
/// that is read before its config is saved (`join::change_storage`).
pub async fn completed(db: &Pool<Sqlite>, mut cfg: SyncConfig) -> CmdResult<SyncConfig> {
    let stored = load_config(db).await;
    if cfg.s3.secret_key.is_none() {
        cfg.s3.secret_key = stored.s3.secret_key;
    }
    if cfg.webdav.password.is_none() {
        cfg.webdav.password = stored.webdav.password;
    }
    if cfg.backend == CLOUD_BACKEND {
        sync_cloud_credentials()
            .ok_or_else(no_cloud)?
            .refresh_hosts()
            .await?;
    }
    cfg.cloud_hosts = load_cloud_hosts(db).await;
    Ok(cfg)
}

/// The bytes of the browser profiles' files on this device: what turning
/// on `profile_files` would send at most. An upper bound: the caches the
/// snapshot leaves out are counted too.
pub fn profile_files_estimate(data_dir: &std::path::Path) -> u64 {
    fn walk(dir: &std::path::Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => 0,
            })
            .sum()
    }
    let Ok(profiles) = std::fs::read_dir(data_dir.join("profiles")) else {
        return 0;
    };
    profiles
        .flatten()
        .map(|p| walk(&p.path().join("firefox-profile")))
        .sum()
}

/// Storage adapter for the configured backend.
pub fn build_storage(cfg: &SyncConfig) -> CmdResult<Box<dyn Storage>> {
    build_storage_signed(cfg, None)
}

/// [`build_storage`] whose backend `cloud` signs its requests with
/// `signer` in place of the one of the credentials: the module `cloud`
/// gives one that signs only as one account (the course of a re-creation
/// of the vault, internal/cloud-recovery.md 14.3). The other backends sign
/// nothing and are built as always.
pub fn build_storage_signed(
    cfg: &SyncConfig,
    signer: Option<Arc<dyn RequestSigner>>,
) -> CmdResult<Box<dyn Storage>> {
    match cfg.backend.as_str() {
        CLOUD_BACKEND => {
            let credentials = sync_cloud_credentials().ok_or_else(no_cloud)?;
            if cfg.cloud_hosts.is_empty() {
                return Err(AppError::other(credentials.why_no_host().unwrap_or_else(
                    || "no host of Veydan Cloud is known on this device yet".into(),
                )));
            }
            let signer = signer.unwrap_or_else(|| credentials.signer());
            let mut storage =
                CloudStorage::new(&cfg.cloud_hosts, signer).map_err(AppError::other)?;
            if let Some(transport) = credentials.transport() {
                storage = storage.with_transport(transport);
            }
            Ok(Box::new(storage))
        }
        "folder" => {
            if cfg.folder_path.trim().is_empty() {
                return Err(AppError::other("sync folder is not set"));
            }
            Ok(Box::new(LocalDir::new(cfg.folder_path.trim())))
        }
        "s3" => {
            let s = &cfg.s3;
            let secret_key = s.secret_key.clone().unwrap_or_default();
            if s.endpoint.is_empty()
                || s.bucket.is_empty()
                || s.access_key.is_empty()
                || secret_key.is_empty()
            {
                return Err(AppError::other("S3 endpoint, bucket and keys are required"));
            }
            let storage = S3Storage::new(S3Config {
                endpoint: s.endpoint.clone(),
                region: if s.region.is_empty() {
                    "us-east-1".into()
                } else {
                    s.region.clone()
                },
                bucket: s.bucket.clone(),
                prefix: s.prefix.clone(),
                access_key: s.access_key.clone(),
                secret_key,
                path_style: s.path_style,
            })
            .map_err(AppError::other)?;
            Ok(Box::new(storage))
        }
        "webdav" => {
            let w = &cfg.webdav;
            if w.url.is_empty() {
                return Err(AppError::other("WebDAV URL is required"));
            }
            let storage = WebDavStorage::new(WebDavConfig {
                url: w.url.clone(),
                username: w.username.clone(),
                password: w.password.clone().unwrap_or_default(),
            })
            .map_err(AppError::other)?;
            Ok(Box::new(storage))
        }
        other => Err(AppError::other(format!("unknown sync backend {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::{ios_model, usable_hostname};

    #[test]
    fn localhost_is_not_a_device_name() {
        assert_eq!(usable_hostname(" workstation \n"), "workstation");
        assert_eq!(usable_hostname("localhost"), "");
        assert_eq!(usable_hostname("Localhost.localdomain"), "");
        assert_eq!(usable_hostname(""), "");
    }

    /// An iPhone is named by its model; the simulator and a system that
    /// tells nothing are an `iPhone`.
    #[test]
    fn an_iphone_is_named_by_its_model() {
        assert_eq!(ios_model(Some("iPhone15,2")), "iPhone15,2");
        assert_eq!(ios_model(Some("iPad13,1\n")), "iPad13,1");
        assert_eq!(ios_model(Some("arm64")), "iPhone");
        assert_eq!(ios_model(Some("")), "iPhone");
        assert_eq!(ios_model(None), "iPhone");
    }
}

#[cfg(test)]
mod cloud_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use veydan_sync::SignFuture;

    struct Signs;

    impl RequestSigner for Signs {
        fn authorization<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Option<[u8; 32]>,
            _: u64,
        ) -> SignFuture<'a> {
            Box::pin(async { Ok("Nostr e30=".to_string()) })
        }
    }

    /// The module `cloud` as the tests see it: hosts to write, a passphrase.
    struct Fake {
        db: Pool<Sqlite>,
        refreshed: AtomicUsize,
        why: RwLock<Option<String>>,
    }

    impl CloudCredentials for Fake {
        fn signer(&self) -> Arc<dyn RequestSigner> {
            Arc::new(Signs)
        }
        fn refresh_hosts(&self) -> BoxFuture<'_, CmdResult<()>> {
            Box::pin(async move {
                self.refreshed.fetch_add(1, Ordering::Relaxed);
                let hosts = ["https://media-eu.example.com/vault".to_string()];
                save_cloud_hosts(&self.db, &hosts).await.map(|_| ())
            })
        }
        fn passphrase(&self) -> BoxFuture<'_, CmdResult<Zeroizing<String>>> {
            Box::pin(async { Ok(Zeroizing::new("derived-from-the-identity".to_string())) })
        }
        fn why_no_host(&self) -> Option<String> {
            self.why.read().ok()?.clone()
        }
    }

    async fn db(dir: &tempfile::TempDir) -> Pool<Sqlite> {
        veydan_core::db::open(&dir.path().join("app.db"), &[veydan_core::SCHEMA])
            .await
            .expect("db")
    }

    /// One test owns the slot of the process: the credentials are global.
    #[tokio::test]
    async fn the_backend_cloud_takes_its_hosts_and_passphrase_from_the_module() {
        let _turn = CLOUD_SLOT_TURN.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let db = db(&dir).await;
        let mut cfg = SyncConfig {
            backend: CLOUD_BACKEND.into(),
            ..SyncConfig::default()
        };
        // Before the module registers: the product has no Veydan Cloud.
        assert!(sync_cloud_credentials().is_none());
        let err = build_storage(&cfg)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("not available"), "{err}");
        settings::set(&db, "sync_backend", CLOUD_BACKEND)
            .await
            .unwrap();
        assert!(vault_opener(&db, "typed".into()).await.is_err());

        let fake = Arc::new(Fake {
            db: db.clone(),
            refreshed: AtomicUsize::new(0),
            why: RwLock::new(None),
        });
        register_sync_cloud_credentials(fake.clone());
        // Registered, but no host known yet.
        let err = build_storage(&cfg)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("no host"), "{err}");
        // The module knows why: its words, not the generic ones.
        *fake.why.write().unwrap() = Some("no_host: not with your own servers".into());
        let err = build_storage(&cfg)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("own servers"), "{err}");
        *fake.why.write().unwrap() = None;

        // A create or a join on the backend cloud: the hosts first, then
        // the module, whatever was typed.
        assert!(matches!(vault_opener(&db, "typed".into()).await.unwrap(), VaultOpener::Cloud(..)));
        assert_eq!(fake.refreshed.load(Ordering::Relaxed), 1);
        cfg = load_config(&db).await;
        assert_eq!(cfg.backend, CLOUD_BACKEND);
        assert_eq!(cfg.cloud_hosts, ["https://media-eu.example.com/vault"]);
        assert!(build_storage(&cfg).is_ok());

        // The form never writes the hosts, and does not erase them.
        save_config(&db, &cfg).await.unwrap();
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("cloud_hosts").is_none());
        assert_eq!(load_cloud_hosts(&db).await.len(), 1);
        assert!(!save_cloud_hosts(&db, &cfg.cloud_hosts).await.unwrap());
        assert!(save_cloud_hosts(&db, &[]).await.unwrap());
        assert!(load_config(&db).await.cloud_hosts.is_empty());

        // The opener of a create or a join is the module, after the hosts;
        // what it does not answer itself goes by its one passphrase.
        let opener = vault_opener(&db, "typed".into()).await.unwrap();
        assert_eq!(fake.refreshed.load(Ordering::Relaxed), 2);
        let VaultOpener::Cloud(module, ask) = opener else {
            panic!("the module opens on the backend cloud");
        };
        let (manifest, vmk) = (module.new_vault().await.unwrap())().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let storage = LocalDir::new(vault.path());
        assert_eq!(ask, Ask::default());
        assert_eq!(module.unlock(&storage, &manifest, ask).await.unwrap().0, vmk.0);
        // Without a module that vouches for it, no vault is a successor.
        let refused = module.successor(&storage, &manifest, "f0").await.err().map(|e| e.to_string());
        assert!(refused.unwrap_or_default().contains(WORD_ROLLED_BACK));
        assert_eq!(manifest.unlock("derived-from-the-identity").unwrap().0, vmk.0);
        assert!(std::fs::read_dir(vault.path()).unwrap().next().is_none());

        // Another backend keeps the passphrase the user typed.
        settings::set(&db, "sync_backend", "folder").await.unwrap();
        assert!(matches!(
            vault_opener(&db, "typed by the user".into()).await.unwrap(),
            VaultOpener::Typed(p) if p.as_str() == "typed by the user"
        ));
        assert_eq!(fake.refreshed.load(Ordering::Relaxed), 2);
        unregister_sync_cloud_credentials();
    }

    #[test]
    fn the_estimate_of_profile_files_counts_their_folders_only() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(profile_files_estimate(dir.path()), 0);
        let p1 = dir.path().join("profiles/p1/firefox-profile/storage");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::write(p1.join("a.sqlite"), vec![0u8; 1000]).unwrap();
        std::fs::write(
            dir.path().join("profiles/p1/firefox-profile/prefs.js"),
            b"12345",
        )
        .unwrap();
        std::fs::write(dir.path().join("profiles/p1/meta.json"), b"not the profile").unwrap();
        std::fs::create_dir_all(dir.path().join("profiles/p2/firefox-profile")).unwrap();
        std::fs::write(dir.path().join("profiles/p2/firefox-profile/x"), b"12").unwrap();
        std::fs::write(dir.path().join("app.db-other"), b"elsewhere").unwrap();
        assert_eq!(profile_files_estimate(dir.path()), 1007);
    }
}
