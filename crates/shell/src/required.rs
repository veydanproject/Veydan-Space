// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The update the network asks for (internal/platform-spec.md 14.8).
//!
//! The project's signed manifest (internal/messenger-wire.md §1) may carry
//! `updates`: a list of `{product, platform?, below, level, url?}`. A build
//! of `product` whose version is below `below` (by the precedence of
//! semver) is asked to update: `block` puts a screen with one button in
//! place of the app, `warn` a banner the person may close until the next
//! start. The version of a build is its `X.Y.Z` alone: an rc carries the
//! version of its release (`scripts/release/meta.sh`), so an rc of 5.3.0
//! is not below 5.3.0 and cannot be told from the release. The entry of the
//! platform of the build (`desktop`, `android`, `ios`) stands before the
//! entry of the product without one; the first of two equal entries counts.
//! An entry that does not read (another product, a platform, a level or a
//! version this build does not know, a field of the wrong type) is skipped
//! with a line on the terminal, never the manifest: a mistake in it locks
//! nobody out. A `url` that is not an `https://` address of the project or
//! of a store ([`allowed_url`]) is dropped and the entry kept.
//!
//! A block is obeyed at once when the page has not shown the app yet in this
//! run ([`update_required_shown`]); one learned later is held
//! ([`UpdateRequired::held`], [`UpdateRequired::held_since`]): the page shows
//! a banner that cannot be closed, and the shell puts the screen of the
//! update in place of the app at a safe moment ([`Required::ripe`]) — every
//! window hidden or minimised, or the app of a phone in the background, for
//! ten minutes with no call and no editor busy in any window, and in any
//! case a day after the hold began, never during a call — or at the next
//! start. Once a page shows the screen of a block, or the shell applies it,
//! every answer is that block until it is lifted: a page opened later, a
//! reload, a second window show it too ([`shown`]). A debug build holds every block of a manifest; it shows the screen
//! (or the banner) with `VEYDAN_UPDATE_REQUIRED_PREVIEW=block|held|warn`, so
//! `make dev` can exercise it. A release build has no way around a block.
//!
//! Where the manifest comes from:
//! - the messenger of Space and Chat gives the manifest it keeps in use, at
//!   its start and after every one it applies ([`offer_signed`],
//!   [`offer_built_in`]), and says whether it asks the project's network
//!   for the next one itself ([`module_asks`]: the Veydan servers chosen);
//! - otherwise (Notes, Pass; Space and Chat with the messenger off, with the
//!   person's own servers, or with a runtime that did not start) the shell
//!   asks the project's places itself, at most once a day ([`run_fetch`]);
//! - while the screen of a block is on, the shell asks again at once at every
//!   start and then every few minutes, whoever else asks, and the screen has
//!   a button that asks at once ([`update_required_check`]): a block made by
//!   mistake lifts within minutes of the manifest that lifts it. Under a
//!   warning or a held block it asks every hour, otherwise once a day, each
//!   with up to a quarter more at random; a metered network too (an ask is a
//!   kilobyte or two, and a phone on mobile data alone must still learn a
//!   block); the project's hosts first, GitHub only when none of them gives
//!   a manifest, and under the screen of a block, when neither did, the
//!   manifest alone through a bridge of the messenger
//!   ([`crate::seams::ManifestBridge`]), without its runtime.
//!
//! Only a manifest signed by the project's key counts; the signed event is
//! kept as it came (the local setting `required_update_manifest`, not
//! synced) and checked again and read with this build's rules at every
//! start, so a field an older build did not know is never lost on the way.
//! A kept event is replaced only by one with a higher `serial`, and none
//! below [`MIN_SERIAL`] is taken (an old manifest served again to a fresh
//! install). The one built into the messenger counts as signed (it is in
//! the binary).

use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{Emitter, Manager, Runtime};
use veydan_core::{settings, AppError, CmdResult, Core};

/// The event the page hears when the answer of [`update_required`] changes;
/// its payload is the new [`UpdateRequired`].
pub const EVENT: &str = "update-required";

/// The local setting: the signed event of the manifest, as it came.
pub(crate) const KEY: &str = "required_update_manifest";
/// The local setting: when the shell last had the manifest by asking for it
/// itself (seconds since the Unix epoch); an ask that failed is not a check.
pub(crate) const KEY_CHECKED: &str = "required_update_checked";
/// How often the shell asks for the manifest by itself.
const INTERVAL_SECS: u64 = 24 * 60 * 60;
/// How often under a warning or a held block.
const HOUR_SECS: u64 = 60 * 60;
/// How often while the screen of a block is on, and the least time between
/// two asks of the loop (a failed one included).
const RETRY_SECS: u64 = 5 * 60;
/// How often the loop looks whether an ask is due and a held block ripe.
const TICK_SECS: u64 = 60;
/// A held block takes the screen of an app away this long (every window
/// hidden or minimised, a phone's app in the background), no call and no
/// editor busy in any window.
pub(crate) const SAFE_AWAY_SECS: u64 = 10 * 60;
/// It takes it at the latest this long after the hold began, an editor busy
/// or not; never during a call.
pub(crate) const HOLD_MAX_SECS: u64 = 24 * 60 * 60;
/// Whether the shell asks the project's places itself when no module does
/// (Notes and Pass; Space and Chat without the messenger's ask): daily with
/// jitter. The owner chose it (B3, 2026-12-07).
const OWN_FETCH: bool = true;
/// The lowest serial taken: that of the manifest built into the messenger
/// of this code (`crates/messenger/transport/manifest/embedded.json`; a test
/// of the shell reads it and holds this no higher). An older signed manifest
/// served again to a fresh install counts for nothing.
pub const MIN_SERIAL: u64 = 14;
/// In the environment of a debug build only: `block`, `held` or `warn`
/// shows that answer (below `99.0.0`) whatever the manifest says, so the
/// screen and the banner can be seen in `make dev`.
const PREVIEW_ENV: &str = "VEYDAN_UPDATE_REQUIRED_PREVIEW";
/// The hosts of GitHub: asked only when no host of the project gave a
/// manifest (the kept serial and [`MIN_SERIAL`] already stop a rollback).
const FALLBACK_HOSTS: &[&str] = &["raw.githubusercontent.com", "github.com"];
/// The hosts of the project that serve pages and downloads (not the media
/// hosts of people's files, not the servers of the network).
const PROJECT_PAGE_HOSTS: &[&str] = &["veydan.net", "www.veydan.net", "my.veydan.net"];

/// The key of the project that signs the manifest
/// (`messenger_transport::PROJECT_MANIFEST_PUBKEY`; a test of the messenger's
/// adapter holds the two equal).
pub const PROJECT_MANIFEST_PUBKEY: &str =
    "9a3df86b487832646de015da85813b568fe3419e5d3d7a6c9a234592a66c6871";
/// Where the project publishes it, in the order asked
/// (`messenger_transport::MANIFEST_URLS`, held equal the same way).
pub const MANIFEST_URLS: &[&str] = &[
    "https://eu-1-media.veydan.net/manifest.json",
    "https://us-1-media.veydan.net/manifest.json",
    "https://raw.githubusercontent.com/veydanproject/Veydan-Manifest/main/manifest.json",
];
/// The signed form: a Nostr event of this kind with this `d` tag.
const MANIFEST_KIND: u64 = 30078;
const MANIFEST_D: &str = "net.veydan.messenger.manifest";
const FORMAT: &str = "veydan-messenger-manifest";
/// A manifest is a few kilobytes (`messenger_transport::remote::MAX_MANIFEST_BYTES`).
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// What the network asks of this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Nothing.
    None,
    /// A banner the person may close.
    Warn,
    /// Nothing but the screen of the update.
    Block,
}

/// The platforms an entry may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    Desktop,
    Android,
    Ios,
}

impl Platform {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "desktop" => Some(Self::Desktop),
            "android" => Some(Self::Android),
            "ios" => Some(Self::Ios),
            _ => None,
        }
    }

    /// The platform of this build.
    fn of_build() -> Self {
        if cfg!(target_os = "android") {
            Self::Android
        } else if cfg!(target_os = "ios") {
            Self::Ios
        } else {
            Self::Desktop
        }
    }
}

/// One entry of `updates` that reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rule {
    product: String,
    platform: Option<Platform>,
    below: Version,
    level: Level,
    url: Option<String>,
}

/// A version as an entry or the app writes it: exactly what semver reads
/// (`messenger_transport::manifest::check_updates` refuses the same).
fn version(text: &str) -> Option<Version> {
    Version::parse(text).ok()
}

/// An address the button of an update may open: `https://`, no control
/// character, no space, a host of `[a-z0-9.-]` (no user, no port) that is a
/// store (`apps.apple.com`, `play.google.com`), the releases of a repository
/// of the project on GitHub (`github.com/veydanproject/<repo>/releases` and
/// below) or a page host of the project ([`PROJECT_PAGE_HOSTS`]).
/// `messenger_transport::manifest::allowed_update_url` is the same.
pub fn allowed_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return false;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return false;
    }
    match host {
        "apps.apple.com" | "play.google.com" => true,
        "github.com" => github_releases(path),
        other => PROJECT_PAGE_HOSTS.contains(&other),
    }
}

/// `/veydanproject/<repo>/releases`, or below it: a repository of the
/// project, no `..` and nothing escaped.
fn github_releases(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/veydanproject/") else {
        return false;
    };
    let (repo, rest) = rest.split_once('/').unwrap_or((rest, ""));
    let repo_ok = !repo.is_empty()
        && repo != "."
        && repo != ".."
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.');
    let releases = rest == "releases"
        || rest.starts_with("releases/")
        || rest.starts_with("releases?")
        || rest.starts_with("releases#");
    repo_ok && releases && !path.contains("..") && !path.contains('%')
}

/// `current` is below `below` by the precedence of semver: a pre-release
/// below its release, build metadata ignored.
pub(crate) fn is_below(current: &Version, below: &Version) -> bool {
    current.cmp_precedence(below).is_lt()
}

/// The entries of `updates` of a manifest document that read, and a
/// sentence for each one skipped (or for the field, when it is not a list).
pub(crate) fn read_rules(document: &Value) -> (Vec<Rule>, Vec<String>) {
    let mut rules = Vec::new();
    let mut skipped = Vec::new();
    let entries = match document.get("updates") {
        None | Some(Value::Null) => return (rules, skipped),
        Some(Value::Array(entries)) => entries,
        Some(_) => return (rules, vec!["updates is not a list".into()]),
    };
    for (i, entry) in entries.iter().enumerate() {
        match rule(entry) {
            Ok((rule, dropped)) => {
                if rules
                    .iter()
                    .any(|r: &Rule| r.product == rule.product && r.platform == rule.platform)
                {
                    skipped.push(format!(
                        "updates[{i}]: a second entry of {}, the first counts",
                        rule.product
                    ));
                    continue;
                }
                if let Some(why) = dropped {
                    skipped.push(format!("updates[{i}]: {why}"));
                }
                rules.push(rule);
            }
            Err(why) => skipped.push(format!("updates[{i}]: {why}")),
        }
    }
    (rules, skipped)
}

/// One entry, and why its `url` was dropped when it was.
fn rule(entry: &Value) -> Result<(Rule, Option<String>), String> {
    let entry = entry.as_object().ok_or("not an object")?;
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    let product = text("product").ok_or("no product")?.to_string();
    let platform = match entry.get("platform") {
        None | Some(Value::Null) => None,
        Some(p) => Some(
            p.as_str()
                .and_then(Platform::parse)
                .ok_or_else(|| format!("platform {p} is not known here"))?,
        ),
    };
    let below = text("below")
        .and_then(version)
        .ok_or("below is not a version")?;
    let level = match text("level") {
        Some("block") => Level::Block,
        Some("warn") => Level::Warn,
        other => return Err(format!("level {other:?} is not known here")),
    };
    let (url, dropped) = match entry.get("url") {
        None | Some(Value::Null) => (None, None),
        Some(Value::String(u)) if allowed_url(u) => (Some(u.clone()), None),
        Some(u) => (
            None,
            Some(format!(
                "url {u} is not an https address of the project or a store, the default place is opened"
            )),
        ),
    };
    Ok((
        Rule {
            product,
            platform,
            below,
            level,
            url,
        },
        dropped,
    ))
}

/// The rule that holds for `product` on `platform` at version `current`:
/// the entry of the platform, else the one of the product; `None` when the
/// version is not below it, or no entry names the product.
pub(crate) fn decide<'a>(
    rules: &'a [Rule],
    product: &str,
    platform: Platform,
    current: &Version,
) -> Option<&'a Rule> {
    let of_product = || rules.iter().filter(|r| r.product == product);
    let rule = of_product()
        .find(|r| r.platform == Some(platform))
        .or_else(|| of_product().find(|r| r.platform.is_none()))?;
    is_below(current, &rule.below).then_some(rule)
}

/// A manifest the shell has read: its serial, its rules, the `http`
/// places it names for the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Read {
    serial: u64,
    rules: Vec<Rule>,
    sources: Vec<String>,
}

/// Read a manifest document (the `content` of the signed event, or the
/// built-in one). Refused when it is not a manifest of format 1 with a
/// serial; what is skipped of `updates` is said on the terminal.
pub(crate) fn read_document(text: &str) -> Result<Read, String> {
    let document: Value = serde_json::from_str(text).map_err(|e| format!("manifest json: {e}"))?;
    if document.get("format").and_then(Value::as_str) != Some(FORMAT)
        || document.get("v").and_then(Value::as_u64) != Some(1)
    {
        return Err("not a manifest of format 1".into());
    }
    let serial = document
        .get("serial")
        .and_then(Value::as_u64)
        .ok_or("the manifest has no serial")?;
    let (rules, skipped) = read_rules(&document);
    for why in skipped {
        eprintln!("shell: the manifest {serial} asks for an update this build skips: {why}");
    }
    let mut sources: Vec<(i64, String)> = document
        .get("sources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.get("type").and_then(Value::as_str) == Some("http"))
        .filter_map(|s| {
            Some((
                s.get("priority").and_then(Value::as_i64).unwrap_or(0),
                s.get("url")?.as_str()?.to_string(),
            ))
        })
        .collect();
    sources.sort_by_key(|s| s.0);
    Ok(Read {
        serial,
        rules,
        sources: sources.into_iter().map(|s| s.1).collect(),
    })
}

/// A Nostr event as it travels (NIP-01).
#[derive(Deserialize)]
struct Event {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u64,
    tags: Vec<Vec<String>>,
    content: String,
    sig: String,
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, pair) in text.as_bytes().chunks(2).enumerate() {
        let pair = std::str::from_utf8(pair).ok()?;
        out[i] = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The document of a signed manifest event: its id is the hash NIP-01
/// gives, its signature (BIP-340) holds for that id and the key `pinned`
/// (hex), its kind and `d` tag are the manifest's.
pub(crate) fn verify_signed(event_json: &str, pinned: &str) -> Result<String, String> {
    let event: Event =
        serde_json::from_str(event_json).map_err(|e| format!("manifest event json: {e}"))?;
    if event.kind != MANIFEST_KIND {
        return Err(format!("manifest event kind {}", event.kind));
    }
    let d = event
        .tags
        .iter()
        .find(|t| t.first().map(String::as_str) == Some("d"))
        .and_then(|t| t.get(1));
    if d.map(String::as_str) != Some(MANIFEST_D) {
        return Err("manifest event has the wrong d tag".into());
    }
    if event.pubkey != pinned.to_ascii_lowercase() {
        return Err("manifest signed by an unexpected key".into());
    }
    let serialized = serde_json::to_string(&serde_json::json!([
        0,
        event.pubkey,
        event.created_at,
        event.kind,
        event.tags,
        event.content
    ]))
    .map_err(|e| e.to_string())?;
    let id: [u8; 32] = Sha256::digest(serialized.as_bytes()).into();
    if hex(&id) != event.id.to_ascii_lowercase() {
        return Err("manifest event id does not match".into());
    }
    let key = unhex::<32>(&event.pubkey)
        .and_then(|k| secp256k1::XOnlyPublicKey::from_slice(&k).ok())
        .ok_or("manifest key is not a key")?;
    let sig = unhex::<64>(&event.sig)
        .and_then(|s| secp256k1::schnorr::Signature::from_slice(&s).ok())
        .ok_or("manifest signature is not a signature")?;
    secp256k1::Secp256k1::verification_only()
        .verify_schnorr(&sig, &id, &key)
        .map_err(|_| "manifest signature is invalid".to_string())?;
    Ok(event.content)
}

/// What the page is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateRequired {
    pub level: Level,
    /// The version of this build.
    pub current: String,
    /// The version the network asks for at least; `None` with `level: none`.
    pub below: Option<String>,
    /// [`update_required_open`] has a place to open: the entry's `url`, the
    /// store's page of the app, or the release page of the product. Not on
    /// an iPhone without a `url` in the entry.
    pub can_open: bool,
    /// The serial of the manifest that asks; `None` with `level: none`.
    pub serial: Option<u64>,
    /// A `block` the shell does not put in place of the app at once: learned
    /// after the page showed the app (never cut a call or an editor), or a
    /// debug build. The page shows its banner and obeys it at a safe moment
    /// or at the next start.
    pub held: bool,
    /// Since when it is held (seconds since the Unix epoch): the page obeys
    /// it a day later at the latest.
    pub held_since: Option<u64>,
}

impl UpdateRequired {
    fn nothing(current: String) -> Self {
        Self {
            level: Level::None,
            current,
            below: None,
            can_open: false,
            serial: None,
            held: false,
            held_since: None,
        }
    }
}

/// The manifests the shell knows and what they ask of this build.
pub(crate) struct Required {
    product: &'static str,
    platform: Platform,
    current: String,
    /// The store that installed the app (`crate::distribution::store`).
    store: Option<&'static str>,
    /// A module asks the project's network for the manifest itself
    /// ([`module_asks`]): the shell does not, unless an update is asked for.
    module_asks: AtomicBool,
    /// A block is obeyed at once until the page shows the app
    /// ([`update_required_shown`]); after that it is held.
    armed: AtomicBool,
    /// The page shows the screen of a block (one held and then obeyed too).
    screen: AtomicBool,
    /// Since when the block of the answer is held (seconds); 0: none.
    held_since: AtomicU64,
    /// A block of a manifest is obeyed at all: not in a debug build.
    enforce: bool,
    /// A debug build's answer from [`PREVIEW_ENV`].
    preview: Option<(Level, bool)>,
    /// Up to a quarter more of each interval but the retry, the same for the
    /// run (per mille), so the devices do not all ask at one moment.
    jitter: u64,
    /// The lowest serial taken ([`MIN_SERIAL`]).
    floor: u64,
    /// [`OWN_FETCH`].
    own_fetch: bool,
    /// When the shell last asked (seconds), whatever came of it; 0: never.
    tried: AtomicU64,
    /// One ask at a time.
    asking: tokio::sync::Mutex<()>,
    known: Mutex<Known>,
    /// The modules that talk to the network and sync stand still: the
    /// screen of a block is in place of the app ([`follow`]). Decided and
    /// changed under this one lock.
    still: Mutex<bool>,
    /// What makes the modules stop or start again ([`on_still`]).
    on_still: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// What each window says the person is in the middle of, by its label
    /// ([`busy`]).
    pages: Mutex<std::collections::BTreeMap<String, Busy>>,
    /// Since when every window of a computer is hidden or minimised
    /// (seconds); 0: one is on the screen.
    away_since: AtomicU64,
    /// What modules run that the person is in the middle of, said by the
    /// module that knows ([`busy_while`]): a browser it launched, a
    /// terminal, a transfer. Counts as an editor busy.
    running: Mutex<Vec<Box<dyn Fn() -> bool + Send + Sync>>>,
}

/// What a window says the person is in the middle of ([`busy`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Busy {
    /// A call under way, ringing included.
    call: bool,
    /// An editor with unsaved changes or typed in lately.
    editor: bool,
    /// When the window said it (seconds).
    at: u64,
}

#[derive(Default)]
struct Known {
    /// Of the signed event kept.
    signed: Option<Read>,
    /// Of the manifest built into a module, given at this start.
    built_in: Option<Read>,
    /// What the page was told last.
    told: Option<UpdateRequired>,
}

impl Known {
    /// The newer of the two.
    fn in_use(&self) -> Option<&Read> {
        match (&self.signed, &self.built_in) {
            (Some(s), Some(b)) => Some(if b.serial > s.serial { b } else { s }),
            (s, b) => s.as_ref().or(b.as_ref()),
        }
    }
}

impl Required {
    pub(crate) fn new(product: &'static str, current: String, store: Option<&'static str>) -> Self {
        let mut required = Self::on(product, Platform::of_build(), current, store);
        required.enforce = !cfg!(debug_assertions);
        if cfg!(debug_assertions) {
            required.preview = std::env::var(PREVIEW_ENV)
                .ok()
                .and_then(|word| preview(&word));
        }
        required.floor = MIN_SERIAL;
        required.jitter = random_permille(250);
        required
    }

    fn on(
        product: &'static str,
        platform: Platform,
        current: String,
        store: Option<&'static str>,
    ) -> Self {
        Self {
            product,
            platform,
            current,
            store,
            module_asks: AtomicBool::new(false),
            armed: AtomicBool::new(true),
            screen: AtomicBool::new(false),
            held_since: AtomicU64::new(0),
            enforce: true,
            preview: None,
            jitter: 0,
            floor: 0,
            own_fetch: OWN_FETCH,
            tried: AtomicU64::new(0),
            asking: tokio::sync::Mutex::new(()),
            known: Mutex::new(Known::default()),
            still: Mutex::new(false),
            on_still: std::sync::OnceLock::new(),
            pages: Mutex::new(Default::default()),
            away_since: AtomicU64::new(0),
            running: Mutex::new(Vec::new()),
        }
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The answer for the page.
    pub(crate) fn answer(&self) -> UpdateRequired {
        if let Some((level, held)) = self.preview {
            return UpdateRequired {
                level,
                current: self.current.clone(),
                below: Some("99.0.0".into()),
                can_open: self.platform != Platform::Ios,
                serial: None,
                held,
                held_since: held.then(now),
            };
        }
        let known = self.known();
        let read = known.in_use();
        let rule = match (read, version(&self.current)) {
            (Some(read), Some(current)) => {
                decide(&read.rules, self.product, self.platform, &current)
            }
            _ => None,
        };
        // A warning no ask can renew (own servers, the shell's own ask off)
        // is not shown; a block stays whatever is chosen.
        let rule = rule.filter(|r| {
            r.level == Level::Block || self.own_fetch || self.module_asks.load(Ordering::SeqCst)
        });
        let Some(rule) = rule else {
            return UpdateRequired::nothing(self.current.clone());
        };
        // Applied ([`shown`], [`Required::ripe`]): every answer is the block
        // in place of the app until it is lifted.
        let held = rule.level == Level::Block
            && !(self.enforce && self.armed.load(Ordering::SeqCst))
            && !self.screen.load(Ordering::SeqCst);
        let since = self.held_since.load(Ordering::SeqCst);
        UpdateRequired {
            level: rule.level,
            current: self.current.clone(),
            below: Some(rule.below.to_string()),
            can_open: match (self.store, self.platform) {
                (Some("play"), _) => true,
                (Some(crate::distribution::APP_STORE), _) | (_, Platform::Ios) => {
                    rule.url.is_some()
                }
                _ => true,
            },
            serial: read.map(|r| r.serial),
            held,
            held_since: (held && since != 0).then_some(since),
        }
    }

    /// The hold begins when a held block is first answered, and ends with it.
    fn note_hold(&self, now: u64) {
        let answer = self.answer_of_manifest();
        if answer.level != Level::Block {
            self.screen.store(false, Ordering::SeqCst);
        }
        if answer.held {
            let _ =
                self.held_since
                    .compare_exchange(0, now.max(1), Ordering::SeqCst, Ordering::SeqCst);
        } else {
            self.held_since.store(0, Ordering::SeqCst);
        }
    }

    /// The answer of the manifests, the preview of a debug build aside.
    fn answer_of_manifest(&self) -> UpdateRequired {
        if self.preview.is_some() {
            return UpdateRequired::nothing(self.current.clone());
        }
        self.answer()
    }

    /// A block is on the screen in place of the app: obeyed at once, or held
    /// and then obeyed by the page.
    fn enforced(&self) -> bool {
        let answer = self.answer_of_manifest();
        answer.level == Level::Block && (!answer.held || self.screen.load(Ordering::SeqCst))
    }

    /// A held block may take the screen now: no call in any window, and the
    /// app away ([`SAFE_AWAY_SECS`], since `away_since`) with no editor busy
    /// in any window, or held for [`HOLD_MAX_SECS`].
    ///
    /// `trusted_from`: an editor a window said busy before this moment does
    /// not count (a phone back from the background: the page said it before
    /// it left, and says anew only now); a call counts whenever it was said.
    fn ripe(&self, now: u64, away_since: u64, trusted_from: u64) -> bool {
        let answer = self.answer_of_manifest();
        if answer.level != Level::Block || !answer.held {
            return false;
        }
        let (call, editor) = {
            let pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
            (
                pages.values().any(|p| p.call),
                pages.values().any(|p| p.editor && p.at >= trusted_from),
            )
        };
        let editor = editor
            || self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|runs| runs());
        if call {
            return false;
        }
        let for_ = |since: u64, secs: u64| since != 0 && now >= since && now - since >= secs;
        let away = for_(away_since, SAFE_AWAY_SECS) && !editor;
        away || for_(self.held_since.load(Ordering::SeqCst), HOLD_MAX_SECS)
    }

    /// How long after the last check the shell asks again: every few minutes
    /// while the screen of a block is on, every hour under a warning or a
    /// held block, daily when no module asks, never otherwise; all but the
    /// first with the run's [`Required::jitter`].
    fn interval(&self) -> Option<u64> {
        let spread = |secs: u64| secs + secs * self.jitter / 1000;
        if self.enforced() {
            Some(RETRY_SECS)
        } else if self.answer_of_manifest().level != Level::None {
            Some(spread(HOUR_SECS))
        } else if !self.module_asks.load(Ordering::SeqCst) && self.own_fetch {
            Some(spread(INTERVAL_SECS))
        } else {
            None
        }
    }

    fn tried(&self) -> Option<u64> {
        Some(self.tried.load(Ordering::SeqCst)).filter(|t| *t != 0)
    }

    /// The `url` of the entry that asks, if it has one.
    fn url(&self) -> Option<String> {
        let known = self.known();
        let current = version(&self.current)?;
        decide(
            &known.in_use()?.rules,
            self.product,
            self.platform,
            &current,
        )?
        .url
        .clone()
    }

    /// Take a signed event: `Ok(true)` when it is newer than the kept one
    /// and is now kept (the caller writes it), `Ok(false)` when it is not
    /// newer; refused when its signature or its document does not hold.
    fn take_signed(&self, event: &str, pinned: &str) -> Result<bool, String> {
        let read = read_document(&verify_signed(event, pinned)?)?;
        if read.serial < self.floor {
            return Err(format!(
                "manifest {} is older than the one built into this build ({})",
                read.serial, self.floor
            ));
        }
        let mut known = self.known();
        if known
            .signed
            .as_ref()
            .is_some_and(|kept| kept.serial >= read.serial)
        {
            return Ok(false);
        }
        known.signed = Some(read);
        Ok(true)
    }

    fn take_built_in(&self, document: &str) -> Result<(), String> {
        let read = read_document(document)?;
        self.known().built_in = Some(read);
        Ok(())
    }

    /// The places to ask for the next manifest: the project's, then the
    /// `http` sources the manifest in use names; `https://` only, each once.
    fn urls(&self) -> Vec<String> {
        let mut urls: Vec<String> = MANIFEST_URLS.iter().map(|u| u.to_string()).collect();
        if let Some(read) = self.known().in_use() {
            urls.extend(read.sources.iter().cloned());
        }
        let mut seen = std::collections::BTreeSet::new();
        urls.retain(|u| u.starts_with("https://") && seen.insert(u.clone()));
        urls
    }

    /// The answer, when it is not what the page was told last.
    fn changed(&self) -> Option<UpdateRequired> {
        self.note_hold(now());
        let answer = self.answer();
        let mut known = self.known();
        if known.told.as_ref() == Some(&answer) {
            return None;
        }
        known.told = Some(answer.clone());
        Some(answer)
    }
}

/// Tell the page when the answer changed.
fn tell<R: Runtime>(app: &tauri::AppHandle<R>, required: &Required) {
    if let Some(answer) = required.changed() {
        if answer.level != Level::None {
            eprintln!(
                "shell: the manifest {:?} asks this build {} to update ({:?}, below {:?})",
                answer.serial, answer.current, answer.level, answer.below
            );
        }
        let _ = app.emit(EVENT, &answer);
    }
    follow(app, required);
}

/// The modules that talk to the network — the messenger with its calls and
/// pushes, the cloud through it, the channels, Tor — and sync stand still
/// while the screen of a block is in place of the app (one obeyed at once,
/// or held and then obeyed), and go again once it is lifted: the code the
/// update replaces does not keep running (platform-spec 14.8). The page of
/// the block and the export of the data work on.
fn follow<R: Runtime>(app: &tauri::AppHandle<R>, required: &Required) {
    let mut kept = required.still.lock().unwrap_or_else(|e| e.into_inner());
    let still = required.enforced();
    if *kept == still {
        return;
    }
    *kept = still;
    eprintln!(
        "shell: the modules that talk to the network {}",
        if still {
            "stop for the update the network asks for"
        } else {
            "go again"
        }
    );
    if let Some(sync) = app.try_state::<veydan_sync_host::SyncManager>() {
        sync.stand_still(still);
    }
    if let Some(act) = required.on_still.get() {
        act();
    }
}

/// At the start, once sync is in place: whether the modules start. Not
/// while a block known from the last start is obeyed at once; sync then
/// stands still from the first moment ([`follow`]).
pub(crate) fn at_start<R: Runtime>(app: &tauri::AppHandle<R>) -> bool {
    let Some(required) = app.try_state::<Required>() else {
        return true;
    };
    follow(app, &required);
    let still = *required.still.lock().unwrap_or_else(|e| e.into_inner());
    !still
}

/// Whether the modules that talk to the network stand still ([`follow`]):
/// none of them starts, by the start of the app or by its switch.
pub(crate) fn stands_still<R: Runtime>(app: &tauri::AppHandle<R>) -> bool {
    app.try_state::<Required>().is_some_and(|required| {
        let still = *required.still.lock().unwrap_or_else(|e| e.into_inner());
        still
    })
}

/// What stops the modules when a block comes to stand in place of the app,
/// and starts them again when it is lifted (it reads [`stands_still`]).
/// Given once, after [`at_start`].
pub(crate) fn on_still<R: Runtime>(app: &tauri::AppHandle<R>, act: Box<dyn Fn() + Send + Sync>) {
    if let Some(required) = app.try_state::<Required>() {
        let _ = required.on_still.set(act);
    }
}

/// Put the service in place, with the event kept at the last start: before
/// the modules are set up, so the first answer is already the right one.
pub(crate) fn manage(app: &mut tauri::App, product: &'static str) {
    let current = app.package_info().version.to_string();
    let required = Required::new(product, current, crate::distribution::store());
    tauri::async_runtime::block_on(load(
        &required,
        &app.state::<Core>().db,
        PROJECT_MANIFEST_PUBKEY,
    ));
    app.manage(required);
}

/// Take the event kept at the last start, checked again and read with
/// this build's rules. Nothing is disarmed here: a block that comes before
/// the page shows the app is still obeyed at once.
async fn load(required: &Required, db: &sqlx::Pool<sqlx::Sqlite>, pinned: &str) {
    if let Some(event) = settings::get(db, KEY).await {
        if let Err(e) = required.take_signed(&event, pinned) {
            eprintln!("shell: the kept manifest is not taken: {e}");
        }
    }
    required.changed();
}

/// A debug build's preview ([`PREVIEW_ENV`]).
fn preview(word: &str) -> Option<(Level, bool)> {
    match word {
        "block" => Some((Level::Block, false)),
        "held" => Some((Level::Block, true)),
        "warn" => Some((Level::Warn, false)),
        _ => None,
    }
}

/// A random number below `bound`, drawn once a run (0 if the system gives
/// no randomness: the interval is then the plain one).
fn random_permille(bound: u64) -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0;
    }
    u64::from_le_bytes(bytes) % bound.max(1)
}

/// A module says whether it asks the project's network for the manifest
/// itself (the messenger with the Veydan servers chosen) and gives each one
/// it applies ([`offer_signed`]): while it does, the shell asks only when an
/// update is asked for. Said again whenever it changes; nothing said, the
/// shell asks itself.
pub fn module_asks<R: Runtime>(app: &tauri::AppHandle<R>, asks: bool) {
    if let Some(required) = app.try_state::<Required>() {
        required.module_asks.store(asks, Ordering::SeqCst);
        tell(app, &required);
    }
}

/// The manifest a module keeps in use, as the project signed it (the event
/// as it came). Taken, and kept for the next start, when its signature is
/// the project's and it is newer than the one kept.
pub async fn offer_signed<R: Runtime>(app: &tauri::AppHandle<R>, event: &str) {
    offer_signed_by(app, event, PROJECT_MANIFEST_PUBKEY).await;
}

async fn offer_signed_by<R: Runtime>(app: &tauri::AppHandle<R>, event: &str, pinned: &str) {
    let Some(required) = app.try_state::<Required>() else {
        return;
    };
    match required.take_signed(event, pinned) {
        Ok(true) => {
            let core = app.state::<Core>();
            if let Err(e) = settings::set(&core.db, KEY, event).await {
                eprintln!("shell: the manifest is not kept for the next start: {e}");
            }
        }
        Ok(false) => {}
        Err(e) => eprintln!("shell: a manifest given by a module is not taken: {e}"),
    }
    tell(app, &required);
}

/// The manifest built into a module, while it is the one in use there.
pub async fn offer_built_in<R: Runtime>(app: &tauri::AppHandle<R>, document: &str) {
    let Some(required) = app.try_state::<Required>() else {
        return;
    };
    if let Err(e) = required.take_built_in(document) {
        eprintln!("shell: the built-in manifest of a module is not taken: {e}");
    }
    tell(app, &required);
}

/// Whether a place is GitHub's, asked only after the project's.
fn is_fallback(url: &str) -> bool {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or("");
    FALLBACK_HOSTS.contains(&host)
}

/// Whether the shell asks for the manifest now: `interval` after the last
/// check (`checked`, an ask that brought a manifest), at once when the
/// clock went back, never when `interval` is `None`; and never sooner than
/// [`RETRY_SECS`] after the last ask (`tried`), so a network that fails is
/// not asked every minute.
pub(crate) fn due(
    checked: Option<u64>,
    tried: Option<u64>,
    now: u64,
    interval: Option<u64>,
) -> bool {
    let Some(interval) = interval else {
        return false;
    };
    let since = |at: Option<u64>| at.map(|at| now.checked_sub(at).unwrap_or(u64::MAX));
    if since(tried).is_some_and(|s| s < RETRY_SECS) {
        return false;
    }
    since(checked).is_none_or(|s| s >= interval)
}

/// Of the manifests at `urls` signed by `pinned`, the one of the highest
/// serial, as the signed event: a place that serves an older one (a mirror
/// behind, an old copy served again) does not win by being asked first.
/// GitHub ([`FALLBACK_HOSTS`]) is asked only when no other place gave one.
/// The error says what went wrong at each place.
pub(crate) async fn fetch_signed(
    fetcher: &impl crate::update::Fetcher,
    urls: &[String],
    pinned: &str,
) -> Result<String, String> {
    let (fallback, first): (Vec<&String>, Vec<&String>) = urls.iter().partition(|u| is_fallback(u));
    let mut errors = Vec::new();
    match newest(fetcher, &first, pinned, &mut errors).await {
        Some(body) => Ok(body),
        None => newest(fetcher, &fallback, pinned, &mut errors)
            .await
            .ok_or_else(|| errors.join("; ")),
    }
}

async fn newest(
    fetcher: &impl crate::update::Fetcher,
    urls: &[&String],
    pinned: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    for url in urls {
        let body = match fetcher.get(url).await {
            Ok(body) if body.len() > MAX_MANIFEST_BYTES => Err("manifest too large".to_string()),
            other => other,
        };
        match body.and_then(|body| {
            verify_signed(&body, pinned)
                .and_then(|doc| read_document(&doc))
                .map(|read| (read.serial, body))
        }) {
            Ok((serial, body)) => {
                if best.as_ref().is_none_or(|(top, _)| serial > *top) {
                    best = Some((serial, body));
                }
            }
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }
    best.map(|(_, body)| body)
}

/// The network, through the HTTP client of sync (one for the run), at most
/// [`MAX_MANIFEST_BYTES`] of a body.
struct Http;

fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = veydan_sync::storage::http_client().map_err(|e| e.to_string())?;
    Ok(CLIENT.get_or_init(|| client))
}

impl crate::update::Fetcher for Http {
    async fn get(&self, url: &str) -> Result<String, String> {
        let client = client()?;
        let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_MANIFEST_BYTES {
                return Err("manifest too large".into());
            }
        }
        String::from_utf8(body).map_err(|_| "manifest is not utf-8".into())
    }
}

/// Ask the project's places for the manifest now and take the newest one
/// signed by `pinned`. Only an ask that brought a manifest is a check
/// ([`KEY_CHECKED`]); a failed one is tried again [`RETRY_SECS`] later at
/// the soonest, and its error is returned.
async fn ask<R: Runtime>(
    app: &tauri::AppHandle<R>,
    fetcher: &impl crate::update::Fetcher,
    now: u64,
    pinned: &str,
) -> Result<(), String> {
    let Some(required) = app.try_state::<Required>() else {
        return Ok(());
    };
    let _turn = required.asking.lock().await;
    required.tried.store(now.max(1), Ordering::SeqCst);
    let urls = required.urls();
    let mut got = fetch_signed(fetcher, &urls, pinned).await;
    // Under the screen of a block, the manifest alone through a bridge of
    // the messenger, last: a block made by mistake must be liftable where
    // the project's places and GitHub are blocked.
    if let Err(direct) = &got {
        let bridge = crate::seams::seam::<dyn crate::seams::ManifestBridge, _, _>(app);
        if let Some(bridge) = bridge.filter(|_| required.enforced()) {
            got = through_bridge(&*bridge, &urls, pinned)
                .await
                .map_err(|e| format!("{direct}; through a bridge: {e}"));
        }
    }
    match got {
        Ok(event) => {
            let core = app.state::<Core>();
            if let Err(e) = settings::set(&core.db, KEY_CHECKED, &now.to_string()).await {
                eprintln!("shell: the time of the manifest check is not kept: {e}");
            }
            offer_signed_by(app, &event, pinned).await;
            Ok(())
        }
        Err(e) => {
            eprintln!("shell: the manifest could not be had: {e}");
            Err(e)
        }
    }
}

/// The manifest through a bridge ([`crate::seams::ManifestBridge`]): the
/// places of the project only (a bridge carries nothing else), the same
/// signature and the same newest serial as any other way.
async fn through_bridge(
    bridge: &dyn crate::seams::ManifestBridge,
    urls: &[String],
    pinned: &str,
) -> Result<String, String> {
    let project: Vec<String> = urls.iter().filter(|u| !is_fallback(u)).cloned().collect();
    let bodies = bridge.fetch(&project).await.map_err(|e| e.to_string())?;
    let fetched = Fetched(project.iter().cloned().zip(bodies).collect());
    fetch_signed(&fetched, &project, pinned).await
}

/// What a bridge answered, by address.
struct Fetched(std::collections::HashMap<String, Result<String, String>>);

impl crate::update::Fetcher for Fetched {
    async fn get(&self, url: &str) -> Result<String, String> {
        self.0
            .get(url)
            .cloned()
            .unwrap_or_else(|| Err("not asked through the bridge".into()))
    }
}

/// Ask when it is due ([`due`], [`Required::interval`]), a metered network
/// too: an ask is a kilobyte or two.
async fn ask_when_due<R: Runtime>(
    app: &tauri::AppHandle<R>,
    fetcher: &impl crate::update::Fetcher,
    now: u64,
    pinned: &str,
) {
    let Some(required) = app.try_state::<Required>() else {
        return;
    };
    let Some(interval) = required.interval() else {
        return;
    };
    if required
        .tried()
        .is_some_and(|t| now >= t && now - t < RETRY_SECS)
    {
        return;
    }
    let core = app.state::<Core>();
    let checked = settings::get(&core.db, KEY_CHECKED)
        .await
        .and_then(|s| s.parse().ok());
    if due(checked, required.tried(), now, Some(interval)) {
        let _ = ask(app, fetcher, now, pinned).await;
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The first ask of a run: at once while the kept manifest puts the screen
/// of a block in place of the app (a block made by mistake must not wait),
/// else when it is due, a little after the start.
async fn first_ask<R: Runtime>(
    app: &tauri::AppHandle<R>,
    fetcher: &impl crate::update::Fetcher,
    now: u64,
    pinned: &str,
) -> bool {
    let asked = app.try_state::<Required>().is_some_and(|r| r.enforced());
    if asked {
        let _ = ask(app, fetcher, now, pinned).await;
    }
    asked
}

/// After the modules are set up: the loop of the shell's own ask.
pub(crate) fn run_fetch(app: &tauri::App) {
    if app.try_state::<Required>().is_none() {
        return;
    }
    let app = app.handle().clone();
    let back = app.clone();
    let _ = LOOK.set(Box::new(move |since| returned(&back, now(), since)));
    tauri::async_runtime::spawn(async move {
        if !first_ask(&app, &Http, now(), PROJECT_MANIFEST_PUBKEY).await {
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        }
        loop {
            ask_when_due(&app, &Http, now(), PROJECT_MANIFEST_PUBKEY).await;
            let since = away_since(&app, now());
            look(&app, now(), since);
            tokio::time::sleep(std::time::Duration::from_secs(TICK_SECS)).await;
        }
    });
}

/// Since when the app is away (seconds; 0: on the screen): every window of
/// a computer hidden or minimised, or none left (closed to the tray), as the
/// shell sees them at each look; the app of a phone in the background, as
/// its system says ([`app_moved`]). The windows gone take their word of
/// what is busy with them.
fn away_since<R: Runtime>(app: &tauri::AppHandle<R>, now: u64) -> u64 {
    let Some(required) = app.try_state::<Required>() else {
        return 0;
    };
    let windows = app.webview_windows();
    required
        .pages
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|label, _| windows.contains_key(label));
    if cfg!(mobile) {
        return PHONE_AWAY_SINCE.load(Ordering::SeqCst);
    }
    let away = windows
        .values()
        .all(|w| !w.is_visible().unwrap_or(true) || w.is_minimized().unwrap_or(false));
    if !away {
        required.away_since.store(0, Ordering::SeqCst);
        return 0;
    }
    let _ = required
        .away_since
        .compare_exchange(0, now.max(1), Ordering::SeqCst, Ordering::SeqCst);
    required.away_since.load(Ordering::SeqCst)
}

/// A held block ripe ([`Required::ripe`]) takes the screen: every window
/// shows the screen of the update, and the modules stop ([`follow`]).
pub(crate) fn look<R: Runtime>(app: &tauri::AppHandle<R>, now: u64, away_since: u64) {
    look_trusting(app, now, away_since, 0);
}

/// [`look`], with what windows said before `trusted_from` of an editor not
/// counted ([`Required::ripe`]).
fn look_trusting<R: Runtime>(
    app: &tauri::AppHandle<R>,
    now: u64,
    away_since: u64,
    trusted_from: u64,
) {
    let Some(required) = app.try_state::<Required>() else {
        return;
    };
    if required.ripe(now, away_since, trusted_from) {
        eprintln!("shell: a held update request takes the screen at a safe moment");
        required.screen.store(true, Ordering::SeqCst);
        tell(app, &required);
    }
}

/// Since when the app of a phone is in the background (seconds); 0: in front.
static PHONE_AWAY_SINCE: AtomicU64 = AtomicU64::new(0);
/// [`look`] with the app, for [`app_moved`], which the system calls without it.
static LOOK: std::sync::OnceLock<Box<dyn Fn(u64) + Send + Sync>> = std::sync::OnceLock::new();

/// The app of a phone came back after `since`: a held block ripe takes the
/// screen before the app is seen again (a frozen app looked at nothing
/// meanwhile). What a page said of an editor before it left is not counted:
/// it says anew only once it is back, and the time away is over by then.
fn returned<R: Runtime>(app: &tauri::AppHandle<R>, now: u64, since: u64) {
    look_trusting(app, now, since, since);
}

/// The app of a phone went to the background (`shown` false) or came back
/// ([`returned`]).
#[cfg_attr(not(mobile), allow(dead_code))]
pub(crate) fn app_moved(shown: bool) {
    if !shown {
        let _ =
            PHONE_AWAY_SINCE.compare_exchange(0, now().max(1), Ordering::SeqCst, Ordering::SeqCst);
        return;
    }
    let since = PHONE_AWAY_SINCE.load(Ordering::SeqCst);
    if let Some(look) = LOOK.get() {
        look(since);
    }
    PHONE_AWAY_SINCE.store(0, Ordering::SeqCst);
}

/// A window says what the person is in the middle of in it at `at`: a
/// call, an editor busy. A held block waits for every window
/// ([`Required::ripe`]).
pub(crate) fn busy<R: Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    call: bool,
    editor: bool,
    at: u64,
) {
    if let Some(required) = app.try_state::<Required>() {
        required
            .pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(label.to_string(), Busy { call, editor, at });
    }
}

/// A module says, by `runs`, whether something it runs is what the person
/// is in the middle of (a browser it launched, an open terminal, a
/// transfer): a held block waits for it as for an editor busy — at the
/// latest the day of the hold ends it ([`Required::ripe`]). Called in the
/// setup of the module; asked at every look, so it must answer at once.
pub fn busy_while<R: Runtime>(app: &tauri::AppHandle<R>, runs: impl Fn() -> bool + Send + Sync + 'static) {
    if let Some(required) = app.try_state::<Required>() {
        required
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(runs));
    }
}

/// [`busy`], said by the window that calls.
#[tauri::command]
pub async fn update_required_busy(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    call: bool,
    editor: bool,
) -> CmdResult<()> {
    busy(&app, window.label(), call, editor, now());
    Ok(())
}

/// What the network asks of this build.
#[tauri::command]
pub async fn update_required(app: tauri::AppHandle) -> CmdResult<UpdateRequired> {
    Ok(match app.try_state::<Required>() {
        Some(required) => required.answer(),
        // A start that did not open the data: nothing is known.
        None => UpdateRequired::nothing(app.package_info().version.to_string()),
    })
}

/// «Check again» of the screen of a block: ask the project's places now,
/// then the answer; refused when no place gave a manifest (offline), so the
/// page says so instead of showing the old answer as new.
#[tauri::command]
pub async fn update_required_check(app: tauri::AppHandle) -> CmdResult<UpdateRequired> {
    check_again(&app, &Http, now(), PROJECT_MANIFEST_PUBKEY).await
}

/// [`update_required_check`] with its places.
pub(crate) async fn check_again<R: Runtime>(
    app: &tauri::AppHandle<R>,
    fetcher: &impl crate::update::Fetcher,
    now: u64,
    pinned: &str,
) -> CmdResult<UpdateRequired> {
    ask(app, fetcher, now, pinned)
        .await
        .map_err(|e| AppError::other(format!("update_required_check_failed: {e}")))?;
    Ok(match app.try_state::<Required>() {
        Some(required) => required.answer(),
        None => UpdateRequired::nothing(app.package_info().version.to_string()),
    })
}

/// What the page shows, said by the page: `app` once the app is on the
/// screen (from then on a new block is held; nothing while a block is
/// enforced), `update` once the screen of a block is in place of the app —
/// applied for every window until it is lifted (the shell then asks every
/// few minutes and the modules stand still).
pub(crate) fn shown<R: Runtime>(app: &tauri::AppHandle<R>, screen: &str) -> CmdResult<()> {
    let Some(required) = app.try_state::<Required>() else {
        return Ok(());
    };
    match screen {
        // A page that shows the app while a block stands in place of it (a
        // window opened later, a reload) changes nothing: it is told the
        // block and shows its screen.
        "app" if required.enforced() => {}
        "app" => required.armed.store(false, Ordering::SeqCst),
        // Applied: every later answer is the block until it is lifted.
        "update" if required.answer_of_manifest().level == Level::Block => {
            required.screen.store(true, Ordering::SeqCst)
        }
        "update" => {}
        other => return Err(AppError::other(format!("unknown screen {other}"))),
    }
    tell(app, &required);
    Ok(())
}

/// [`shown`].
#[tauri::command]
pub async fn update_required_shown(app: tauri::AppHandle, screen: String) -> CmdResult<()> {
    shown(&app, &screen)
}

/// The place the button of the update opens. A copy Google Play installed:
/// its page in Play, whatever the entry says (Play forbids another way). An
/// iPhone: the entry's `url` (the App Store page of the app; this build
/// knows no id of its own), else nothing. Elsewhere the entry's `url`, else
/// the latest release of the product (a computer whose updater cannot do
/// it, an APK).
pub(crate) fn place(
    url: Option<String>,
    store: Option<&str>,
    platform: Platform,
    identifier: &str,
    endpoint: Option<&str>,
) -> Option<String> {
    match (store, platform) {
        (Some("play"), _) => Some(format!(
            "https://play.google.com/store/apps/details?id={identifier}"
        )),
        (Some(crate::distribution::APP_STORE), _) | (_, Platform::Ios) => url,
        _ => url.or_else(|| {
            endpoint?
                .split_once("/latest/download/")
                .map(|(base, _)| format!("{base}/latest"))
        }),
    }
}

/// Open the place of the update ([`place`]) in the system browser or the
/// store. Refused while nothing asks for an update.
#[tauri::command]
pub async fn update_required_open(app: tauri::AppHandle) -> CmdResult<()> {
    let required = app
        .try_state::<Required>()
        .ok_or_else(|| AppError::other("nothing asks for an update"))?;
    if required.answer().level == Level::None {
        return Err(AppError::other("nothing asks for an update"));
    }
    let endpoint = crate::update::endpoint(&app);
    let target = place(
        required.url(),
        required.store,
        required.platform,
        &app.config().identifier,
        endpoint.as_deref(),
    )
    .ok_or_else(|| AppError::other("no place to update from"))?;
    crate::update::open(&app, &target)
}

#[cfg(test)]
mod tests;
