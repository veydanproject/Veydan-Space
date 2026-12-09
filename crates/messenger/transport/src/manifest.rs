// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Infrastructure manifest, version 1.
//!
//! The manifest tells a fresh install which relays and media servers to use,
//! per region, and where to look for newer manifests. It is our own format,
//! modelled on the region/stable-id design of the previous project but
//! simplified to flat lists tagged with regions.
//!
//! Two shapes are accepted:
//!
//! - **content**: the bare JSON document (`parse_content`). Only the
//!   embedded, compiled-in manifest is trusted in this shape.
//! - **signed**: a Nostr event of kind 30078 with `d = MANIFEST_D` whose
//!   `content` is the document (`parse_signed`). Signature and, when the
//!   caller pins one, the author key are verified. Every remote source must
//!   use this shape. Being a plain Nostr event, the same document can be
//!   served over HTTP or published to a relay without any extra format.
//!
//! Anti-rollback is by `serial`: a manifest is applied only when its serial
//! is greater than the last applied one.

use messenger_core::{MessengerError, PubKey, RelayUrl, Result};
use messenger_vlink::BridgeRef;
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const FORMAT: &str = "veydan-messenger-manifest";
pub const VERSION: u32 = 1;
pub const MANIFEST_KIND: u16 = 30078;
pub const MANIFEST_D: &str = "net.veydan.messenger.manifest";
/// Region tag meaning "every region".
pub const REGION_ANY: &str = "*";
pub const REGION_DEFAULT: &str = "default";

/// The manifest compiled into the binary (trust tier: embedded).
pub const EMBEDDED_MANIFEST_JSON: &str = include_str!("../manifest/embedded.json");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub v: u32,
    pub serial: u64,
    pub issued_at: i64,
    #[serde(default)]
    pub regions: Vec<String>,
    #[serde(default)]
    pub relays: Vec<ManifestRelay>,
    #[serde(default)]
    pub media: Vec<ManifestMedia>,
    #[serde(default)]
    pub sources: Vec<ManifestSource>,
    /// Push servers. Absent in manifests written before pushes existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub push: Vec<ManifestPush>,
    /// Call nodes (`vcall`): STUN, TURN and the SFU of groups. Absent in
    /// manifests written before calls existed; a client then takes nodes
    /// from the registry and its own settings only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<ManifestCall>,
    /// The hosts of `/vault/`, the storage of Veydan Cloud
    /// (internal/vcloud-plan.md 3.3, 4.8). Absent in manifests written
    /// before it; a client then has no host for the backend `cloud`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub storage: Vec<ManifestStorage>,
    /// The registries of bridges and of volunteers' call nodes (VLink),
    /// `https://…/vlink` without a trailing slash: a client asks
    /// `<registry>/v1/list` and `<registry>/v1/calls`, the first that
    /// answers. Nothing of this is built into the app. Absent in manifests
    /// written before it; a client then fetches no list of bridges and no
    /// volunteers' nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub registries: Vec<String>,
    /// Bridges to start from before any list was fetched, a reference each
    /// (`address:port#id`, as a bridge's `vlink id --addr` prints it). Tried
    /// after the user's own and the listed ones. May be empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridges: Vec<String>,
    /// Keys the network refuses (internal/messenger-wire.md §1): a person
    /// found, on a confirmed report, to have harmed a child, by the
    /// decision of a person of the project, never of a machine. 64 hex,
    /// lowercase. A client treats each as blocked for as long as the
    /// manifest names it: nothing of it is shown or let in and nothing goes
    /// to it, whatever servers carry it. Absent in manifests written before
    /// it, and left out when empty, so that such a manifest is written, and
    /// signed, as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub banned_keys: Vec<String>,
    /// Groups the network closes (internal/messenger-wire.md §1): a group
    /// found, on a confirmed report, to serve the harm of a child, by the
    /// decision of a person of the project, as [`Manifest::banned_keys`].
    /// Each is the `h` of the group's events, at most
    /// [`MAX_BANNED_GROUP_CHARS`] visible ASCII characters, the list sorted
    /// and each listed once. A client takes nothing of such a group in and
    /// sends nothing to it for as long as the manifest names it; what the
    /// device holds of it stays, shown as closed. Absent in manifests
    /// written before it, and left out when empty, so that such a manifest
    /// is written, and signed, as before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub banned_groups: Vec<String>,
    /// The versions of the apps the network asks to be updated
    /// (internal/messenger-wire.md §1, «Обязательное обновление»): a list
    /// of `{product, platform?, below, level, url?}`. Kept as it came, any
    /// JSON at all: it is read by the shell of every product
    /// (`crates/shell/src/required.rs`), which ignores an entry it cannot
    /// read, so a mistake in it never makes a client refuse the manifest.
    /// Here it is only carried, so that `sign` writes it as the document
    /// had it, and checked there ([`check_updates`]): the tooling refuses
    /// to sign an entry the apps would ignore. Absent in manifests written
    /// before it, and left out when absent, so that such a manifest is
    /// written, and signed, as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<serde_json::Value>,
}

/// The products an entry of [`Manifest::updates`] may name.
pub const UPDATE_PRODUCTS: [&str; 4] = ["space", "notes", "pass", "chat"];
/// The platforms an entry of [`Manifest::updates`] may name.
pub const UPDATE_PLATFORMS: [&str; 3] = ["desktop", "android", "ios"];
/// The levels of an entry of [`Manifest::updates`].
pub const UPDATE_LEVELS: [&str; 2] = ["block", "warn"];

/// A `below` the apps read: exactly what `semver::Version::parse` takes
/// (no `v`, no space, no leading zero), as `crates/shell/src/required.rs`.
fn semver_shaped(text: &str) -> bool {
    semver::Version::parse(text).is_ok()
}

/// The hosts of the project that serve its pages and downloads: the site
/// and the web cabinet, not the hosts of the network (media, relays, push),
/// which serve what users upload.
pub const PROJECT_PAGE_HOSTS: [&str; 3] = ["veydan.net", "www.veydan.net", "my.veydan.net"];

/// An address the button of an update may open: `https://`, no control
/// character, no space or backslash, a host of lower-case letters, digits,
/// dots and dashes alone (no user, no port), and that host a store (the App
/// Store, Google Play), GitHub for the releases of a repository of the
/// project (`/veydanproject/<repo>/releases` and below) or a page host of
/// the project ([`PROJECT_PAGE_HOSTS`]). The same as
/// `veydan_shell::required::allowed_url`.
pub fn allowed_update_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return false;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(end);
    if host.is_empty()
        || !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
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
        && repo.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.');
    let releases = rest == "releases"
        || rest.starts_with("releases/")
        || rest.starts_with("releases?")
        || rest.starts_with("releases#");
    repo_ok && releases && !path.contains("..") && !path.contains('%')
}

/// The released versions `manifest-sign --released` names:
/// `space=5.3.0,chat=5.3.0` (a product of [`UPDATE_PRODUCTS`] once each).
pub fn parse_released(text: &str) -> std::result::Result<BTreeMap<String, semver::Version>, String> {
    let mut released = BTreeMap::new();
    for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (product, version) = pair.split_once('=').ok_or_else(|| format!("'{pair}' is not product=X.Y.Z"))?;
        if !UPDATE_PRODUCTS.contains(&product) {
            return Err(format!("'{product}' is not one of {UPDATE_PRODUCTS:?}"));
        }
        let version = semver::Version::parse(version).map_err(|e| format!("'{version}' of {product}: {e}"))?;
        if released.insert(product.to_string(), version).is_some() {
            return Err(format!("{product} is named twice"));
        }
    }
    Ok(released)
}

/// The entries of `updates` that would ask for a version nobody can have:
/// a `below` above the last released version of its product (`released`,
/// what the owner names when signing), or a product he did not name. A
/// block below a version not released yet locks everybody out with no
/// update to take.
pub fn check_released(updates: &serde_json::Value, released: &BTreeMap<String, semver::Version>) -> Vec<String> {
    let mut problems = Vec::new();
    for (i, entry) in updates.as_array().into_iter().flatten().enumerate() {
        let product = entry.get("product").and_then(|p| p.as_str()).unwrap_or("");
        let Some(below) = entry.get("below").and_then(|b| b.as_str()).and_then(|b| semver::Version::parse(b).ok()) else {
            continue;
        };
        match released.get(product) {
            None => problems.push(format!("updates[{i}]: no released version of {product} named (--released {product}=X.Y.Z)")),
            Some(top) if below.cmp_precedence(top).is_gt() => problems.push(format!(
                "updates[{i}]: below {below} is above the released {product} {top}: nobody could update to it"
            )),
            Some(_) => {}
        }
    }
    problems
}

/// What is wrong with the entries of [`Manifest::updates`], one sentence a
/// mistake; empty when every entry would be obeyed. The apps read the same
/// rules (`crates/shell/src/required.rs`) and skip what this names.
pub fn check_updates(updates: &serde_json::Value) -> Vec<String> {
    let Some(entries) = updates.as_array() else {
        return vec!["updates is not a list".into()];
    };
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_object() else {
            problems.push(format!("updates[{i}] is not an object"));
            continue;
        };
        let text = |key: &str| entry.get(key).and_then(|v| v.as_str());
        let product = text("product").unwrap_or("");
        if !UPDATE_PRODUCTS.contains(&product) {
            problems.push(format!("updates[{i}]: product '{product}' is not one of {UPDATE_PRODUCTS:?}"));
        }
        let platform = match entry.get("platform") {
            None => None,
            Some(p) => match p.as_str() {
                Some(p) if UPDATE_PLATFORMS.contains(&p) => Some(p),
                _ => {
                    problems.push(format!("updates[{i}]: platform {p} is not one of {UPDATE_PLATFORMS:?}"));
                    None
                }
            },
        };
        let below = text("below").unwrap_or("");
        if !semver_shaped(below) {
            problems.push(format!("updates[{i}]: below '{below}' is not a version X.Y.Z[-pre] as semver writes it"));
        }
        let level = text("level").unwrap_or("");
        if !UPDATE_LEVELS.contains(&level) {
            problems.push(format!("updates[{i}]: level '{level}' is not one of {UPDATE_LEVELS:?}"));
        }
        if let Some(url) = entry.get("url") {
            if !url.as_str().is_some_and(allowed_update_url) {
                problems.push(format!("updates[{i}]: url {url} is not an https address of the project or a store"));
            }
        }
        if !seen.insert((product.to_string(), platform.map(str::to_string))) {
            problems.push(format!("updates[{i}]: a second entry of {product} {}: the apps take the first", platform.unwrap_or("(every platform)")));
        }
    }
    problems
}

/// The longest id of a group [`Manifest::banned_groups`] may name: the
/// longest a report may name (`messenger_evidence::MAX_GROUP_ID_CHARS`), so
/// that whatever group was reported can be closed.
pub const MAX_BANNED_GROUP_CHARS: usize = 128;

/// A host of `/vault/` (vstore), as a manifest names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestStorage {
    /// The `public_url` of vstore, `https://…/vault`, without a trailing
    /// slash: the tag `u` of NIP-98 starts with it.
    pub url: String,
    /// Regions served, `*` for any (internal/vcloud-plan.md 3.3).
    #[serde(default)]
    pub regions: Vec<String>,
    /// Lower is tried first; equal keeps the manifest's order.
    #[serde(default)]
    pub priority: u32,
}

/// Who runs a call node, and so how far it is trusted (the "trust level"
/// setting: any / the project's and own / own only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallNodeClass {
    /// The project's own servers.
    Project,
    /// Somebody who offered a node to everybody.
    Volunteer,
    /// The user's or the team's own node. Never in a manifest, which the
    /// project signs; named here because server sets share the word.
    Own,
    /// Reserved for Veydan Cloud (paid nodes bound to a subscription): a
    /// manifest may carry it, a client of today leaves such nodes alone.
    Cloud,
    /// A class this client does not know, from a newer manifest: the node
    /// is skipped, the manifest is still taken.
    #[serde(other)]
    Unknown,
}

/// A call node, as a manifest names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestCall {
    /// `address:control_port#id`: a bare IP address, the TLS port of the
    /// node's control channel, and its id (64 hex characters, the hash of
    /// its Ed25519 key) that TLS is pinned to.
    #[serde(rename = "ref")]
    pub node: String,
    /// STUN and TURN over UDP and TCP.
    pub turn_port: u16,
    /// The SFU; 0 when the node has none.
    #[serde(default)]
    pub sfu_port: u16,
    pub class: CallNodeClass,
    #[serde(default)]
    pub regions: Vec<String>,
}

impl ManifestCall {
    /// The control address and the id of `node`, when it is well formed.
    pub fn parse_ref(&self) -> Option<(std::net::SocketAddr, String)> {
        let (addr, id) = self.node.trim().split_once('#')?;
        let addr: std::net::SocketAddr = addr.parse().ok()?;
        let ok = id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit());
        (ok && addr.port() != 0).then(|| (addr, id.to_ascii_lowercase()))
    }

    /// A node a client of today may call through: the classes it knows
    /// and does not hold back.
    pub fn usable(&self) -> bool {
        matches!(
            self.class,
            CallNodeClass::Project | CallNodeClass::Volunteer
        )
    }
}

/// A server that watches relays for the user and wakes the phone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPush {
    pub id: String,
    /// `https://…`, without a trailing slash.
    pub url: String,
    #[serde(default)]
    pub regions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRelay {
    /// Stable logical id. Changing `url` under the same id means "same
    /// relay, new address" and migrates stored references.
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub regions: Vec<String>,
    #[serde(default = "yes")]
    pub read: bool,
    #[serde(default = "yes")]
    pub write: bool,
    #[serde(default)]
    pub auth: Option<ManifestAuth>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ManifestAuth {
    /// NIP-42 challenge/response with the user's key.
    Nip42,
    /// Static key gate in front of the relay: sent as `?key=` on the
    /// WebSocket URL. It is shipped with the manifest, so it protects the
    /// relay from the open internet, not from app users.
    ApiKey { key: String },
}

impl ManifestAuth {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Nip42 => "nip42",
            Self::ApiKey { .. } => "api_key",
        }
    }

    pub fn secret(&self) -> Option<&str> {
        match self {
            Self::ApiKey { key } => Some(key),
            Self::Nip42 => None,
        }
    }
}

fn default_media_kind() -> String {
    "blossom".into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestMedia {
    pub id: String,
    pub url: String,
    /// `blossom` (default) or `s3`.
    #[serde(default = "default_media_kind", rename = "type")]
    pub kind: String,
    /// S3 only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// S3 only; the signing region, not a manifest region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_region: Option<String>,
    #[serde(default)]
    pub regions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ManifestSource {
    Http {
        url: String,
        #[serde(default)]
        regions: Vec<String>,
        #[serde(default)]
        priority: i32,
    },
    Nostr {
        pubkey: String,
        #[serde(default)]
        relays: Vec<String>,
        #[serde(default)]
        regions: Vec<String>,
        #[serde(default)]
        priority: i32,
    },
}

fn yes() -> bool {
    true
}

/// `https://host…` with no userinfo, query, fragment, space or trailing
/// slash: a base that paths are appended to.
fn plain_https_base(url: &str) -> bool {
    let plain = reqwest::Url::parse(url)
        .is_ok_and(|u| u.username().is_empty() && u.password().is_none() && u.host_str().is_some());
    url.starts_with("https://")
        && plain
        && !url.ends_with('/')
        && !url.contains(['?', '#'])
        && !url.chars().any(char::is_whitespace)
}

impl Manifest {
    /// Parse a bare document. Use only for the embedded manifest.
    pub fn parse_content(json: &str) -> Result<Self> {
        let m: Manifest = serde_json::from_str(json)
            .map_err(|e| MessengerError::Invalid(format!("manifest json: {e}")))?;
        m.validate()?;
        Ok(m)
    }

    /// Parse a signed manifest event. `expected_pubkey` (hex) pins the
    /// author; pass `None` only in tests.
    pub fn parse_signed(event_json: &str, expected_pubkey: Option<&str>) -> Result<Self> {
        let event: Event = serde_json::from_str(event_json)
            .map_err(|e| MessengerError::Invalid(format!("manifest event json: {e}")))?;
        event
            .verify()
            .map_err(|_| MessengerError::Invalid("manifest signature is invalid".into()))?;
        if event.kind.as_u16() != MANIFEST_KIND {
            return Err(MessengerError::Invalid(format!(
                "manifest event kind {} != {MANIFEST_KIND}",
                event.kind.as_u16()
            )));
        }
        if event.tags.identifier().as_deref() != Some(MANIFEST_D) {
            return Err(MessengerError::Invalid(
                "manifest event has wrong d tag".into(),
            ));
        }
        if let Some(expected) = expected_pubkey {
            if event.pubkey.to_hex() != expected.to_ascii_lowercase() {
                return Err(MessengerError::Invalid(
                    "manifest signed by an unexpected key".into(),
                ));
            }
        }
        Self::parse_content(&event.content)
    }

    /// Produce the signed event JSON for this manifest. Used by tests today
    /// and by the operator tooling later.
    pub fn sign(&self, keys: &Keys) -> Result<String> {
        self.validate()?;
        // Only here, not in `validate`: a client that cannot read an entry
        // skips it and keeps the manifest; the tooling refuses to sign one.
        if let Some(updates) = &self.updates {
            let problems = check_updates(updates);
            if !problems.is_empty() {
                return Err(MessengerError::Invalid(problems.join("; ")));
            }
        }
        let content = serde_json::to_string(self)?;
        let event = EventBuilder::new(Kind::from(MANIFEST_KIND), content)
            .tag(Tag::identifier(MANIFEST_D))
            .custom_created_at(Timestamp::from_secs(self.issued_at.max(0) as u64))
            .finalize(keys)
            .map_err(|e| MessengerError::Crypto(e.to_string()))?;
        let signed = serde_json::to_string(&event)?;
        // A client takes no larger body (`remote::MAX_MANIFEST_BYTES`): one
        // that grew past it (a long `banned_keys`, some 69 bytes a key in
        // the event) would leave every device on the manifest before it.
        if signed.len() > crate::remote::MAX_MANIFEST_BYTES {
            return Err(MessengerError::Invalid(format!(
                "the signed manifest is {} bytes, clients take at most {}",
                signed.len(),
                crate::remote::MAX_MANIFEST_BYTES
            )));
        }
        Ok(signed)
    }

    pub fn validate(&self) -> Result<()> {
        if self.format != FORMAT {
            return Err(MessengerError::Invalid(format!(
                "manifest format '{}' unsupported",
                self.format
            )));
        }
        if self.v != VERSION {
            return Err(MessengerError::Invalid(format!(
                "manifest v{} unsupported",
                self.v
            )));
        }
        let mut ids = BTreeSet::new();
        for r in &self.relays {
            if r.id.trim().is_empty() {
                return Err(MessengerError::Invalid(format!(
                    "relay '{}' has an empty id",
                    r.url
                )));
            }
            if !ids.insert(r.id.as_str()) {
                return Err(MessengerError::Invalid(format!(
                    "duplicate relay id '{}'",
                    r.id
                )));
            }
            if RelayUrl::parse(&r.url).is_none() {
                return Err(MessengerError::Invalid(format!(
                    "relay '{}' has an invalid url '{}'",
                    r.id, r.url
                )));
            }
            if let Some(ManifestAuth::ApiKey { key }) = &r.auth {
                if key.trim().is_empty()
                    || key
                        .chars()
                        .any(|c| c.is_whitespace() || c == '&' || c == '#')
                {
                    return Err(MessengerError::Invalid(format!(
                        "relay '{}' has an invalid api key",
                        r.id
                    )));
                }
            }
        }
        let mut media_ids = BTreeSet::new();
        for m in &self.media {
            if m.id.trim().is_empty() || !media_ids.insert(m.id.as_str()) {
                return Err(MessengerError::Invalid(format!(
                    "bad media server id '{}'",
                    m.id
                )));
            }
            if !matches!(m.kind.as_str(), "blossom" | "s3") {
                return Err(MessengerError::Invalid(format!(
                    "media server '{}' has an unknown type",
                    m.id
                )));
            }
            if m.kind == "s3" && m.bucket.as_deref().unwrap_or("").is_empty() {
                return Err(MessengerError::Invalid(format!(
                    "media server '{}' needs a bucket",
                    m.id
                )));
            }
            if !(m.url.starts_with("https://") || m.url.starts_with("http://")) {
                return Err(MessengerError::Invalid(format!(
                    "media server '{}' url must be http(s)",
                    m.id
                )));
            }
        }
        let mut call_ids = BTreeSet::new();
        for c in &self.calls {
            let Some((_, id)) = c.parse_ref() else {
                return Err(MessengerError::Invalid(format!(
                    "call node '{}' is not address:port#id",
                    c.node
                )));
            };
            if !call_ids.insert(id) {
                return Err(MessengerError::Invalid(format!(
                    "call node '{}' is listed twice",
                    c.node
                )));
            }
            if c.turn_port == 0 {
                return Err(MessengerError::Invalid(format!(
                    "call node '{}' has no turn port",
                    c.node
                )));
            }
            // The project signs the manifest: it cannot name the user's own nodes.
            if c.class == CallNodeClass::Own {
                return Err(MessengerError::Invalid(format!(
                    "call node '{}' is of the class own",
                    c.node
                )));
            }
        }
        let mut storage_urls = BTreeSet::new();
        for s in &self.storage {
            // A signed NIP-98 event goes there: https only and no userinfo, as for `/cloud/`.
            if !plain_https_base(&s.url) {
                return Err(MessengerError::Invalid(format!(
                    "storage host '{}' is not an https URL without a trailing slash",
                    s.url
                )));
            }
            if !storage_urls.insert(s.url.as_str()) {
                return Err(MessengerError::Invalid(format!(
                    "storage host '{}' is listed twice",
                    s.url
                )));
            }
        }
        let mut registries = BTreeSet::new();
        for r in &self.registries {
            // The paths of the registry are appended to it.
            if !plain_https_base(r) {
                return Err(MessengerError::Invalid(format!(
                    "registry '{r}' is not an https URL without a trailing slash"
                )));
            }
            if !registries.insert(r.as_str()) {
                return Err(MessengerError::Invalid(format!(
                    "registry '{r}' is listed twice"
                )));
            }
        }
        let mut bridges = BTreeSet::new();
        for b in &self.bridges {
            let Ok(bridge) = b.parse::<BridgeRef>() else {
                return Err(MessengerError::Invalid(format!(
                    "bridge '{b}' is not address:port#id"
                )));
            };
            if !bridges.insert(bridge.id) {
                return Err(MessengerError::Invalid(format!(
                    "bridge '{b}' is listed twice"
                )));
            }
        }
        // Written by the project's tooling, which signs through `sign` and
        // so through this check: a key in another shape is a mistake to
        // catch before it is published, not one to guess at on a phone.
        let mut banned = BTreeSet::new();
        for k in &self.banned_keys {
            let lower_hex = k.len() == 64 && k.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            if !lower_hex {
                return Err(MessengerError::Invalid(format!(
                    "banned key '{k}' is not 64 lowercase hex"
                )));
            }
            if !banned.insert(k.as_str()) {
                return Err(MessengerError::Invalid(format!(
                    "banned key '{k}' is listed twice"
                )));
            }
        }
        // Sorted, so that one list is always one document and a change of
        // it reads as one; an id listed twice is out of order too.
        for (i, g) in self.banned_groups.iter().enumerate() {
            let shaped = !g.is_empty()
                && g.len() <= MAX_BANNED_GROUP_CHARS
                && g.bytes().all(|b| b.is_ascii_graphic());
            if !shaped {
                return Err(MessengerError::Invalid(format!(
                    "banned group '{g}' is not 1 to {MAX_BANNED_GROUP_CHARS} visible ASCII characters"
                )));
            }
            if i > 0 && self.banned_groups[i - 1].as_str() >= g.as_str() {
                return Err(MessengerError::Invalid(format!(
                    "banned group '{g}' is out of order or listed twice"
                )));
            }
        }
        Ok(())
    }

    /// The keys the network refuses ([`Manifest::banned_keys`]). All of
    /// them: [`Manifest::validate`] refused a manifest with one that does
    /// not read.
    pub fn banned(&self) -> Vec<PubKey> {
        self.banned_keys.iter().filter_map(|k| PubKey::parse(k)).collect()
    }

    /// The bridges to start from ([`Manifest::bridges`]), in the manifest's
    /// order. All of them: [`Manifest::validate`] refused a manifest with
    /// one that does not read.
    pub fn bridge_refs(&self) -> Vec<BridgeRef> {
        self.bridges.iter().filter_map(|b| b.parse().ok()).collect()
    }

    /// Hosts of `/vault/` for `region`, by the rule of the media servers,
    /// lower `priority` first and the manifest's order among equals.
    pub fn storage_for_region(&self, region: &str) -> Vec<&ManifestStorage> {
        let has = self
            .storage
            .iter()
            .any(|s| s.regions.iter().any(|g| g == region));
        let tag = if has || region == REGION_DEFAULT {
            region
        } else {
            REGION_DEFAULT
        };
        let mut hosts: Vec<&ManifestStorage> = self
            .storage
            .iter()
            .filter(|s| s.regions.iter().any(|g| g == tag || g == REGION_ANY))
            .collect();
        hosts.sort_by_key(|s| s.priority);
        hosts
    }

    /// `true` when this manifest may replace one with `last_serial`.
    pub fn passes_anti_rollback(&self, last_serial: Option<u64>) -> bool {
        match last_serial {
            None => true,
            Some(last) => self.serial > last,
        }
    }

    /// Relays for `region`: entries tagged with the region or `*`. When the
    /// region has no dedicated relays, the `default` ones are used instead
    /// (plus `*`). Order is the manifest order.
    pub fn relays_for_region(&self, region: &str) -> Vec<&ManifestRelay> {
        let pick = |tag: &str| -> Vec<&ManifestRelay> {
            self.relays
                .iter()
                .filter(|r| r.regions.iter().any(|g| g == tag || g == REGION_ANY))
                .collect()
        };
        let dedicated = self
            .relays
            .iter()
            .any(|r| r.regions.iter().any(|g| g == region));
        if dedicated || region == REGION_DEFAULT {
            pick(region)
        } else {
            pick(REGION_DEFAULT)
        }
    }

    /// Push servers for `region`, by the rule of the media servers: the
    /// region's own when it has any, the `default` ones otherwise.
    pub fn push_for_region(&self, region: &str) -> Vec<&ManifestPush> {
        let has = self
            .push
            .iter()
            .any(|p| p.regions.iter().any(|g| g == region));
        let tag = if has || region == REGION_DEFAULT {
            region
        } else {
            REGION_DEFAULT
        };
        self.push
            .iter()
            .filter(|p| p.regions.iter().any(|g| g == tag || g == REGION_ANY))
            .collect()
    }

    /// Call nodes for `region`, by the rule of the push servers, among the
    /// nodes a client of today may use (`ManifestCall::usable`): `cloud`
    /// and unknown classes are left out before the region is looked at.
    pub fn calls_for_region(&self, region: &str) -> Vec<&ManifestCall> {
        let usable = || self.calls.iter().filter(|c| c.usable());
        let has = usable().any(|c| c.regions.iter().any(|g| g == region));
        let tag = if has || region == REGION_DEFAULT {
            region
        } else {
            REGION_DEFAULT
        };
        usable()
            .filter(|c| c.regions.iter().any(|g| g == tag || g == REGION_ANY))
            .collect()
    }

    pub fn media_for_region(&self, region: &str) -> Vec<&ManifestMedia> {
        let has = self
            .media
            .iter()
            .any(|m| m.regions.iter().any(|g| g == region));
        let tag = if has || region == REGION_DEFAULT {
            region
        } else {
            REGION_DEFAULT
        };
        self.media
            .iter()
            .filter(|m| m.regions.iter().any(|g| g == tag || g == REGION_ANY))
            .collect()
    }
}

/// A manifest-managed relay as currently stored, for diffing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRelay {
    pub id: String,
    pub url: RelayUrl,
}

/// What applying a manifest changes. `renamed` carries `(id, old, new)` so
/// stored references (scoped relays, routes) can be rewritten by id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelayChanges {
    pub added: Vec<ManifestRelay>,
    pub removed: Vec<RelayUrl>,
    pub renamed: Vec<(String, RelayUrl, RelayUrl)>,
    /// Entries whose url is unchanged (flags may still differ).
    pub kept: Vec<ManifestRelay>,
}

impl RelayChanges {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.renamed.is_empty()
    }
}

/// Pure diff between what is stored and what the manifest says for a region.
pub fn diff_relays(stored: &[StoredRelay], target: &[&ManifestRelay]) -> RelayChanges {
    let by_id: HashMap<&str, &StoredRelay> = stored.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut out = RelayChanges::default();
    let mut seen_ids = BTreeSet::new();
    for t in target {
        seen_ids.insert(t.id.as_str());
        let Some(url) = RelayUrl::parse(&t.url) else {
            continue;
        };
        match by_id.get(t.id.as_str()) {
            Some(s) if s.url == url => out.kept.push((*t).clone()),
            Some(s) => out.renamed.push((t.id.clone(), s.url.clone(), url)),
            None => out.added.push((*t).clone()),
        }
    }
    for s in stored {
        if !seen_ids.contains(s.id.as_str()) {
            out.removed.push(s.url.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        Manifest {
            format: FORMAT.into(),
            v: VERSION,
            serial: 5,
            issued_at: 1_759_000_000,
            regions: vec!["default".into(), "ru".into()],
            relays: vec![
                ManifestRelay {
                    id: "eu-1".into(),
                    url: "wss://eu1.example".into(),
                    regions: vec!["default".into()],
                    read: true,
                    write: true,
                    auth: None,
                },
                ManifestRelay {
                    id: "ru-1".into(),
                    url: "wss://ru1.example".into(),
                    regions: vec!["ru".into()],
                    read: true,
                    write: true,
                    auth: Some(ManifestAuth::Nip42),
                },
                ManifestRelay {
                    id: "any".into(),
                    url: "wss://any.example".into(),
                    regions: vec!["*".into()],
                    read: true,
                    write: false,
                    auth: None,
                },
            ],
            media: vec![ManifestMedia {
                id: "m1".into(),
                url: "https://media.example".into(),
                regions: vec!["default".into()],
                kind: "blossom".into(),
                bucket: None,
                s3_region: None,
            }],
            sources: vec![ManifestSource::Http {
                url: "https://cfg.example/m.json".into(),
                regions: vec![],
                priority: 10,
            }],
            push: vec![ManifestPush {
                id: "p1".into(),
                url: "https://push.example".into(),
                regions: vec!["default".into()],
            }],
            calls: vec![
                call(
                    "203.0.113.7:8443",
                    'a',
                    CallNodeClass::Project,
                    &["default"],
                ),
                call("198.51.100.9:443", 'b', CallNodeClass::Volunteer, &["ru"]),
                call("192.0.2.1:443", 'c', CallNodeClass::Cloud, &["*"]),
            ],
            storage: vec![],
            registries: vec![],
            bridges: vec![],
            banned_keys: vec![],
            banned_groups: vec![],
            updates: None,
        }
    }

    const BRIDGE_ID: &str = "9c5f434def40ebc2879201642bab6c69063578c4a302aa92de5918b3663ffbfc";

    #[test]
    fn registries_and_bridges_come_from_the_manifest_and_old_manifests_have_none() {
        // A manifest written before them reads, with none; written again it
        // is the same document, so its signature is the same too.
        let old = serde_json::to_string(&sample()).unwrap();
        assert!(!old.contains("registries") && !old.contains("bridges"));
        let read = Manifest::parse_content(&old).unwrap();
        assert!(
            read.registries.is_empty() && read.bridges.is_empty() && read.bridge_refs().is_empty()
        );

        let mut m = sample();
        m.registries = vec![
            "https://hub.example.com/vlink".into(),
            "https://hub-2.example.com:8443/vlink".into(),
        ];
        m.bridges = vec![
            format!("203.0.113.7:443#{BRIDGE_ID}"),
            format!("[2001:db8::7]:8443#{}", "a".repeat(64)),
        ];
        m.validate().unwrap();
        let refs = m.bridge_refs();
        assert_eq!(
            refs.iter().map(|b| b.addr.to_string()).collect::<Vec<_>>(),
            ["203.0.113.7:443", "[2001:db8::7]:8443"]
        );
        assert_eq!(refs[0].id.to_string(), BRIDGE_ID);

        // Signed and read back unchanged; a field of a later manifest is skipped.
        let keys = Keys::generate();
        assert_eq!(
            Manifest::parse_signed(&m.sign(&keys).unwrap(), Some(&keys.public_key().to_hex()))
                .unwrap(),
            m
        );
        let json = serde_json::to_string(&m)
            .unwrap()
            .replace("\"bridges\":", "\"hubs\":[],\"bridges\":");
        assert_eq!(Manifest::parse_content(&json).unwrap(), m);
    }

    #[test]
    fn registries_and_bridges_are_validated() {
        let bad = |registries: &[&str], bridges: &[&str]| {
            let mut m = sample();
            m.registries = registries.iter().map(|r| r.to_string()).collect();
            m.bridges = bridges.iter().map(|b| b.to_string()).collect();
            m.validate().is_err()
        };
        assert!(!bad(&["https://hub.example.com/vlink"], &[]));
        assert!(bad(&["http://hub.example.com/vlink"], &[]), "https only");
        assert!(
            bad(&["https://hub.example.com/vlink/"], &[]),
            "the paths are appended"
        );
        assert!(bad(&["https://hub.example.com/vlink?x=1"], &[]));
        assert!(bad(&["https://user@hub.example.com/vlink"], &[]));
        assert!(
            bad(
                &[
                    "https://hub.example.com/vlink",
                    "https://hub.example.com/vlink"
                ],
                &[]
            ),
            "twice"
        );
        let bridge = format!("203.0.113.7:443#{BRIDGE_ID}");
        assert!(!bad(&[], &[&bridge]), "a bridge without a registry is fine");
        assert!(bad(&[], &["203.0.113.7:443"]), "no id");
        assert!(
            bad(&[], &[&format!("bridge.example.com:443#{BRIDGE_ID}")]),
            "a name, not an address"
        );
        assert!(
            bad(&[], &[&bridge, &bridge.replace(":443", ":8443")]),
            "the same id twice"
        );
    }

    /// The `updates` of the document, as the owner writes them.
    fn updates_json() -> serde_json::Value {
        serde_json::json!([
            { "product": "space", "below": "5.3.0", "level": "block" },
            { "product": "space", "platform": "ios", "below": "5.3.0-rc.2", "level": "warn", "url": "https://apps.apple.com/app/id1" },
            { "product": "notes", "below": "5.0.15", "level": "warn" }
        ])
    }

    #[test]
    fn updates_are_carried_as_they_came_and_old_manifests_have_none() {
        // A manifest written before the field reads, with none, and is
        // written again as the same document: its signature still holds.
        let old = serde_json::to_string(&sample()).unwrap();
        assert!(!old.contains("updates"));
        let read = Manifest::parse_content(&old).unwrap();
        assert_eq!(read.updates, None);
        assert_eq!(serde_json::to_string(&read).unwrap(), old);

        // Signed by the tooling: the entries come back as they were written,
        // and they are under the signature.
        let mut m = sample();
        m.updates = Some(updates_json());
        assert!(check_updates(&updates_json()).is_empty());
        let keys = Keys::generate();
        let signed = m.sign(&keys).unwrap();
        let back = Manifest::parse_signed(&signed, Some(&keys.public_key().to_hex())).unwrap();
        assert_eq!(back.updates, Some(updates_json()));
        let changed = signed.replace("5.0.15", "5.0.16");
        assert_ne!(changed, signed);
        assert!(Manifest::parse_signed(&changed, None).is_err(), "the entries are signed");
    }

    /// A client never refuses a manifest for its `updates`: whatever it
    /// holds, the relays and the rest are taken (the shell skips what it
    /// cannot read). Only the tooling refuses to sign it.
    #[test]
    fn a_manifest_with_updates_a_client_cannot_read_is_still_taken() {
        for updates in [
            serde_json::json!("block everything"),
            serde_json::json!({ "space": "5.3.0" }),
            serde_json::json!([1, null, { "product": 7 }, { "product": "space", "below": "soon", "level": "block" }]),
            serde_json::json!([{ "product": "drive", "below": "1.0.0", "level": "block" }]),
            serde_json::json!([{ "product": "space", "platform": "web", "below": "1.0.0", "level": "block" }]),
            serde_json::json!([{ "product": "space", "below": "5.3.0", "level": "nag" }]),
            serde_json::json!(null),
        ] {
            let mut doc = serde_json::to_value(sample()).unwrap();
            doc["updates"] = updates.clone();
            let m = Manifest::parse_content(&doc.to_string()).unwrap_or_else(|e| panic!("{updates}: {e}"));
            assert_eq!(m.relays, sample().relays);
            if !updates.is_null() {
                let mut to_sign = m.clone();
                to_sign.updates = Some(updates.clone());
                let refused = to_sign.sign(&Keys::generate()).unwrap_err().to_string();
                assert!(refused.contains("updates"), "{updates}: {refused}");
            }
        }
    }

    #[test]
    fn the_tooling_names_every_entry_the_apps_would_skip() {
        let problems = check_updates(&serde_json::json!([
            { "product": "space", "below": "5.3", "level": "block" },
            { "product": "notes", "platform": "android", "below": "05.3.0", "level": "block" },
            { "product": "chat", "below": "5.3.0", "level": "block", "url": "http://plain.example" },
            { "product": "pass", "platform": "ios", "below": "5.3.0-rc.1", "level": "warn" },
            { "product": "pass", "platform": "ios", "below": "5.4.0", "level": "block" },
            { "product": "notes", "below": "v5.0.15+build.7", "level": "warn" }
        ]));
        assert_eq!(problems.len(), 5, "{problems:?}");
        assert!(problems[0].starts_with("updates[0]: below '5.3'"));
        assert!(problems[1].starts_with("updates[1]: below '05.3.0'"));
        assert!(problems[2].starts_with("updates[2]: url"));
        assert!(problems[3].starts_with("updates[4]: a second entry of pass ios"));
        assert!(problems[4].starts_with("updates[5]: below 'v5.0.15+build.7'"), "no v: the apps skip it");
        assert!(semver_shaped("5.3.0") && semver_shaped("5.3.0-rc.2") && semver_shaped("0.0.0-alpha-1+x.y"));
        assert!(!semver_shaped("5.3.0-") && !semver_shaped("5.3.0-rc..1") && !semver_shaped("5.3.x"));
    }

    /// `below` is what `semver::Version::parse` reads, nothing more: the
    /// apps skip the rest, so the tooling refuses it.
    #[test]
    fn below_is_exactly_what_semver_reads() {
        for bad in ["v5.3.0", " 5.3.0", "5.3.0 ", "5.3.0-rc.01", "99999999999999999999.0.0", "5.3.0+"] {
            assert!(!semver_shaped(bad), "{bad:?}");
            assert_eq!(check_updates(&serde_json::json!([{ "product": "space", "below": bad, "level": "block" }])).len(), 1, "{bad:?}");
        }
        for good in ["5.3.0", "5.3.0-rc.2+007", "0.0.0-x-y.1"] {
            assert!(semver_shaped(good), "{good:?}");
        }
    }

    /// The button opens an https address of the project or of a store only.
    #[test]
    fn an_update_url_is_an_https_address_of_the_project_or_a_store() {
        for good in [
            "https://apps.apple.com/app/veydan/id123",
            "https://play.google.com/store/apps/details?id=net.veydan.mobile",
            "https://github.com/veydanproject/Veydan-Space/releases/latest",
            "https://github.com/veydanproject/Veydan-Notes/releases",
            "https://github.com/veydanproject/Veydan-Pass/releases?q=5.3",
            "https://veydan.net/download",
            "https://www.veydan.net/space#top",
            "https://my.veydan.net/",
        ] {
            assert!(allowed_update_url(good), "{good}");
        }
        for bad in [
            "http://veydan.net/",
            // Only the page hosts: not those of what users upload, not git.
            "https://eu-1-media.veydan.net/space.apk",
            "https://git.veydan.net/veydanproject/monorepo",
            "https://Get.Veydan.net/space",
            "https://VEYDAN.NET/",
            // Only the releases of a repository of the project.
            "https://github.com/veydanproject/Veydan-Space",
            "https://github.com/veydanproject/Veydan-Space/raw/main/x.apk",
            "https://github.com/veydanproject/releases",
            "https://github.com/veydanproject/../releases",
            "https://github.com/veydanproject/Veydan-Space/releases/../../x",
            "https://veydan.net.evil.example/",
            "https://evilveydan.net/",
            "https://github.com/someone/Veydan-Space",
            "https://github.com/veydanproject/../someone/x",
            "https://github.com/veydanproject/%2E%2E/someone/x",
            "https://veydan.net@evil.example/",
            "https://veydan.net:8443/",
            "https://veydan.net/a\nb",
            "https://veydan.net/a\u{7}b",
            "https://veydan.net/a b",
            "https://veydan.net\\@evil.example/",
        ] {
            assert!(!allowed_update_url(bad), "{bad:?}");
        }
        let problems = check_updates(&serde_json::json!([
            { "product": "space", "below": "5.3.0", "level": "block", "url": "https://evil.example/space" }
        ]));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("not an https address of the project or a store"));
    }

    /// `manifest-sign --released`: a `below` above the last release of its
    /// product, or of a product not named, is refused.
    #[test]
    fn a_below_above_the_last_release_is_refused() {
        let released = parse_released("space=5.3.0, chat=5.2.5").unwrap();
        assert_eq!(released.len(), 2);
        let updates = serde_json::json!([
            { "product": "space", "below": "5.3.0", "level": "block" },
            { "product": "space", "platform": "ios", "below": "5.3.1", "level": "block" },
            { "product": "chat", "below": "5.3.0-rc.1", "level": "warn" },
            { "product": "notes", "below": "5.0.15", "level": "warn" }
        ]);
        let problems = check_released(&updates, &released);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].starts_with("updates[1]: below 5.3.1 is above the released space 5.3.0"));
        assert!(problems[1].starts_with("updates[2]: below 5.3.0-rc.1 is above the released chat 5.2.5"));
        assert!(problems[2].starts_with("updates[3]: no released version of notes"));
        assert!(check_released(&serde_json::json!([]), &BTreeMap::new()).is_empty());
        assert!(parse_released("drive=1.0.0").is_err());
        assert!(parse_released("space=5.3").is_err());
        assert!(parse_released("space=5.3.0,space=5.3.1").is_err());
        assert!(parse_released("space").is_err());
    }

    #[test]
    fn banned_keys_come_from_the_manifest_and_old_manifests_have_none() {
        // A manifest written before the field reads, with no key, and is
        // written again as the same document: its signature still holds.
        let old = serde_json::to_string(&sample()).unwrap();
        assert!(!old.contains("banned_keys"));
        let read = Manifest::parse_content(&old).unwrap();
        assert!(read.banned_keys.is_empty() && read.banned().is_empty());
        assert_eq!(serde_json::to_string(&read).unwrap(), old);

        let mut m = sample();
        m.banned_keys = vec!["ab".repeat(32), "cd".repeat(32)];
        m.validate().unwrap();
        assert_eq!(
            m.banned()
                .iter()
                .map(|k| k.as_hex().to_string())
                .collect::<Vec<_>>(),
            ["ab".repeat(32), "cd".repeat(32)]
        );

        // Signed with the rest of the document: read back as it was signed,
        // and a key changed or taken out of the signed event breaks it.
        let keys = Keys::generate();
        let signed = m.sign(&keys).unwrap();
        assert_eq!(
            Manifest::parse_signed(&signed, Some(&keys.public_key().to_hex())).unwrap(),
            m
        );
        let changed = signed.replace(&"cd".repeat(32), &"ef".repeat(32));
        assert_ne!(changed, signed);
        assert!(
            Manifest::parse_signed(&changed, None).is_err(),
            "the list is signed"
        );
        // `content` is a JSON string inside the event, so its quotes are escaped.
        let dropped = signed.replace(&format!(",\\\"{}\\\"", "cd".repeat(32)), "");
        assert_ne!(
            dropped, signed,
            "the pattern must match the serialized event"
        );
        assert!(
            Manifest::parse_signed(&dropped, None).is_err(),
            "so is what it holds"
        );
    }

    #[test]
    fn banned_keys_are_validated() {
        let bad = |keys: &[String]| {
            let mut m = sample();
            m.banned_keys = keys.to_vec();
            m.validate().is_err()
        };
        assert!(!bad(&["0a".repeat(32)]));
        assert!(bad(&["0A".repeat(32)]), "lowercase only");
        assert!(bad(&["0a".repeat(31)]), "too short");
        assert!(bad(&[format!("npub1{}", "q".repeat(59))]), "hex, not npub");
        assert!(bad(&[format!(" {}", "0a".repeat(32))]), "no space");
        assert!(bad(&["0a".repeat(32), "0a".repeat(32)]), "twice");

        // A list no client would fetch is not signed.
        let mut m = sample();
        m.banned_keys = (0..1_000u32).map(|i| format!("{i:064x}")).collect();
        m.validate().unwrap();
        let err = m.sign(&Keys::generate()).unwrap_err().to_string();
        assert!(err.contains("clients take at most"), "{err}");
    }

    #[test]
    fn banned_groups_come_from_the_manifest_and_old_manifests_have_none() {
        // A manifest written before the field reads without a group, and is
        // written again as the same document: its signature still holds.
        let old = serde_json::to_string(&sample()).unwrap();
        assert!(!old.contains("banned_groups"));
        let read = Manifest::parse_content(&old).unwrap();
        assert!(read.banned_groups.is_empty());
        assert_eq!(serde_json::to_string(&read).unwrap(), old);

        let mut m = sample();
        m.banned_groups = vec!["ab".repeat(32), "cd".repeat(32)];
        m.validate().unwrap();
        let keys = Keys::generate();
        let signed = m.sign(&keys).unwrap();
        let back = Manifest::parse_signed(&signed, Some(&keys.public_key().to_hex())).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.banned_groups, ["ab".repeat(32), "cd".repeat(32)]);
        // `content` is a JSON string inside the event, so its quotes are escaped.
        let dropped = signed.replace(&format!(",\\\"{}\\\"", "cd".repeat(32)), "");
        assert_ne!(dropped, signed, "the pattern must match the serialized event");
        assert!(Manifest::parse_signed(&dropped, None).is_err(), "the list is signed");
    }

    #[test]
    fn banned_groups_are_validated() {
        let bad = |groups: &[String]| {
            let mut m = sample();
            m.banned_groups = groups.to_vec();
            m.validate().is_err()
        };
        assert!(!bad(&["0a".repeat(32)]));
        assert!(!bad(&["a".into(), "b-1_x".into()]), "any visible id, not only hex");
        assert!(!bad(&["x".repeat(MAX_BANNED_GROUP_CHARS)]));
        assert!(bad(&["x".repeat(MAX_BANNED_GROUP_CHARS + 1)]), "too long");
        assert!(bad(&[String::new()]), "empty");
        assert!(bad(&["a b".into()]), "no space");
        assert!(bad(&["группа".into()]), "ASCII only");
        assert!(bad(&["b".into(), "a".into()]), "sorted");
        assert!(bad(&["a".into(), "a".into()]), "once");
    }

    fn vault(url: &str, regions: &[&str], priority: u32) -> ManifestStorage {
        ManifestStorage {
            url: url.into(),
            regions: regions.iter().map(|r| r.to_string()).collect(),
            priority,
        }
    }

    #[test]
    fn storage_hosts_come_by_region_and_priority_and_old_manifests_have_none() {
        // A manifest written before `storage[]` reads, with no host; written
        // again it is the same document.
        let old = serde_json::to_string(&sample()).unwrap();
        assert!(!old.contains("storage"));
        assert!(Manifest::parse_content(&old).unwrap().storage.is_empty());

        let mut m = sample();
        m.storage = vec![
            vault("https://media-us.example.com/vault", &["default"], 20),
            vault("https://media-eu.example.com/vault", &["default"], 10),
            vault("https://media-ru.example.com/vault", &["ru"], 0),
            vault("https://media-any.example.com/vault", &["*"], 30),
        ];
        m.validate().unwrap();
        let urls = |region: &str| {
            m.storage_for_region(region)
                .iter()
                .map(|s| s.url.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            urls("default"),
            [
                "https://media-eu.example.com/vault",
                "https://media-us.example.com/vault",
                "https://media-any.example.com/vault"
            ]
        );
        assert_eq!(
            urls("ru"),
            [
                "https://media-ru.example.com/vault",
                "https://media-any.example.com/vault"
            ]
        );
        assert_eq!(
            urls("mars"),
            urls("default"),
            "unknown region falls back to default"
        );

        // Signed and read back; a field of a later entry is skipped.
        let keys = Keys::generate();
        assert_eq!(
            Manifest::parse_signed(&m.sign(&keys).unwrap(), None).unwrap(),
            m
        );
        let json = serde_json::to_string(&m)
            .unwrap()
            .replace("\"priority\":0", "\"priority\":0,\"weight\":7");
        assert_eq!(Manifest::parse_content(&json).unwrap(), m);
        let bare = serde_json::to_string(&m)
            .unwrap()
            .replace(",\"priority\":0", "");
        assert_eq!(
            Manifest::parse_content(&bare).unwrap().storage[2].priority,
            0,
            "priority defaults to 0"
        );
    }

    #[test]
    fn storage_hosts_are_validated() {
        let bad = |url: &str| {
            let mut m = sample();
            m.storage = vec![vault(url, &["*"], 0)];
            m.validate().is_err()
        };
        assert!(bad("ftp://media.example.com/vault"));
        assert!(
            bad("https://media.example.com/vault/"),
            "a trailing slash breaks the tag u"
        );
        assert!(bad("https://media.example.com/vault?x=1"));
        assert!(bad("https://media.example.com/va ult"));
        assert!(
            bad("http://media.example.com/vault"),
            "a signed request never goes in clear text"
        );
        assert!(bad("https://user@evil.example.com/vault"), "no userinfo");
        assert!(bad("https://user:pass@media.example.com/vault"));
        assert!(!bad("https://media.example.com/vault"));
        assert!(!bad("https://media.example.com:8443/vault"));
        let mut m = sample();
        m.storage = vec![
            vault("https://a.example.com/vault", &["*"], 0),
            vault("https://a.example.com/vault", &["ru"], 1),
        ];
        assert!(m.validate().is_err(), "the same host twice");
    }

    fn call(addr: &str, id: char, class: CallNodeClass, regions: &[&str]) -> ManifestCall {
        ManifestCall {
            node: format!("{addr}#{}", id.to_string().repeat(64)),
            turn_port: 3478,
            sfu_port: 0,
            class,
            regions: regions.iter().map(|r| r.to_string()).collect(),
        }
    }

    #[test]
    fn call_nodes_by_region_leave_out_what_a_client_of_today_does_not_use() {
        let m = sample();
        m.validate().unwrap();
        let ids = |region: &str| {
            m.calls_for_region(region)
                .iter()
                .map(|c| c.node.split(':').next().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("default"), vec!["203.0.113.7"]);
        assert_eq!(ids("ru"), vec!["198.51.100.9"]);
        assert_eq!(
            ids("mars"),
            vec!["203.0.113.7"],
            "unknown region falls back to default"
        );
        let (addr, id) = m.calls[0].parse_ref().unwrap();
        assert_eq!(
            (addr.to_string(), id),
            ("203.0.113.7:8443".to_string(), "a".repeat(64))
        );

        // A class of a newer manifest is skipped, the manifest is taken.
        let json = serde_json::to_string(&m)
            .unwrap()
            .replace("\"cloud\"", "\"satellite\"");
        let newer = Manifest::parse_content(&json).unwrap();
        assert_eq!(newer.calls[2].class, CallNodeClass::Unknown);
        assert_eq!(newer.calls_for_region("default").len(), 1);
    }

    #[test]
    fn call_nodes_are_validated() {
        let bad = |change: fn(&mut Manifest)| {
            let mut m = sample();
            change(&mut m);
            m.validate().is_err()
        };
        assert!(
            bad(|m| m.calls[0].node = "eu-1.veydan.net:443#".to_string() + &"a".repeat(64)),
            "a name, not an address"
        );
        assert!(
            bad(|m| m.calls[0].node = "203.0.113.7:8443".into()),
            "no id"
        );
        assert!(
            bad(|m| m.calls[0].node = format!("203.0.113.7:8443#{}", "z".repeat(64))),
            "id not hex"
        );
        assert!(
            bad(|m| m.calls[0].node = format!("203.0.113.7:0#{}", "a".repeat(64))),
            "port 0"
        );
        assert!(
            bad(|m| m.calls[1].node = m.calls[0].node.replace("8443", "443")),
            "the same id twice"
        );
        assert!(bad(|m| m.calls[0].turn_port = 0));
        assert!(
            bad(|m| m.calls[0].class = CallNodeClass::Own),
            "the project cannot name own nodes"
        );
        assert!(
            !bad(|m| m.calls[0].node = format!("[2001:db8::7]:443#{}", "A".repeat(64))),
            "v6 and upper case are fine"
        );
    }

    #[test]
    fn a_manifest_without_call_nodes_is_written_as_before() {
        // Old clients and old signatures see the very same document.
        let mut m = sample();
        m.calls.clear();
        let json = serde_json::to_string(&m).unwrap();
        assert!(!json.contains("calls"));
        assert_eq!(Manifest::parse_content(&json).unwrap(), m);
        let keys = Keys::generate();
        assert_eq!(
            Manifest::parse_signed(&sample().sign(&keys).unwrap(), None).unwrap(),
            sample()
        );
    }

    #[test]
    fn embedded_manifest_parses() {
        // What the built-in manifest must be, whatever servers it names: a
        // change of servers is a change of embedded.json alone, not of this
        // test.
        let m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        assert!(m.serial > 0);
        assert!(
            m.relays
                .iter()
                .map(|r| r.url.as_str())
                .chain(m.media.iter().map(|x| x.url.as_str()))
                .chain(m.push.iter().map(|p| p.url.as_str()))
                .all(|u| u
                    .split("://")
                    .nth(1)
                    .and_then(|h| h.split(['/', ':']).next())
                    .is_some_and(|h| h.ends_with(".veydan.net"))),
            "the embedded manifest names only the project's own servers"
        );
        assert!(
            m.relays
                .iter()
                .any(|r| matches!(r.auth, Some(ManifestAuth::ApiKey { .. }))),
            "project relay is gated"
        );
        // Call nodes, when the owner adds them, are the project's own.
        assert!(
            m.calls.iter().all(|c| c.class == CallNodeClass::Project),
            "the embedded manifest names only the project's call nodes"
        );
        // Every region it names, the default one and an unknown one get a
        // relay, a media server and a push server.
        let regions = m
            .regions
            .iter()
            .map(String::as_str)
            .chain([REGION_DEFAULT, "nowhere"]);
        for region in regions {
            assert!(
                !m.relays_for_region(region).is_empty(),
                "no relay for {region}"
            );
            assert!(
                !m.media_for_region(region).is_empty(),
                "no media server for {region}"
            );
            assert!(
                !m.push_for_region(region).is_empty(),
                "no push server for {region}"
            );
        }
    }

    #[test]
    fn region_resolution() {
        let m = sample();
        let d: Vec<_> = m
            .relays_for_region("default")
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(d, vec!["eu-1", "any"]);
        let ru: Vec<_> = m
            .relays_for_region("ru")
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(ru, vec!["ru-1", "any"]);
        let unknown: Vec<_> = m
            .relays_for_region("mars")
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(
            unknown,
            vec!["eu-1", "any"],
            "unknown region falls back to default"
        );
        assert_eq!(m.media_for_region("ru").len(), 1);
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let m = sample();
        let keys = Keys::generate();
        let signed = m.sign(&keys).unwrap();
        let back = Manifest::parse_signed(&signed, Some(&keys.public_key().to_hex())).unwrap();
        assert_eq!(back, m);

        let other = Keys::generate();
        assert!(
            Manifest::parse_signed(&signed, Some(&other.public_key().to_hex())).is_err(),
            "pinned key mismatch"
        );

        // `content` is a JSON string inside the event, so its quotes are escaped.
        let tampered = signed.replace("\\\"serial\\\":5", "\\\"serial\\\":9");
        assert_ne!(
            tampered, signed,
            "the tamper pattern must match the serialized event"
        );
        assert!(
            Manifest::parse_signed(&tampered, None).is_err(),
            "content change breaks signature"
        );
    }

    #[test]
    fn rejects_wrong_kind_and_d_tag() {
        let m = sample();
        let keys = Keys::generate();
        let content = serde_json::to_string(&m).unwrap();
        let wrong_kind = EventBuilder::new(Kind::from(1u16), content.clone())
            .tag(Tag::identifier(MANIFEST_D))
            .finalize(&keys)
            .unwrap();
        assert!(
            Manifest::parse_signed(&serde_json::to_string(&wrong_kind).unwrap(), None).is_err()
        );
        let wrong_d = EventBuilder::new(Kind::from(MANIFEST_KIND), content)
            .tag(Tag::identifier("other"))
            .finalize(&keys)
            .unwrap();
        assert!(Manifest::parse_signed(&serde_json::to_string(&wrong_d).unwrap(), None).is_err());
    }

    #[test]
    fn validation_catches_bad_ids_and_urls() {
        let mut m = sample();
        m.relays[1].id = "eu-1".into();
        assert!(m.validate().is_err(), "duplicate id");
        let mut m = sample();
        m.relays[0].url = "https://not-a-relay".into();
        assert!(m.validate().is_err(), "bad relay url");
        let mut m = sample();
        m.format = "other".into();
        assert!(m.validate().is_err());
        let mut m = sample();
        m.v = 2;
        assert!(m.validate().is_err());
    }

    #[test]
    fn anti_rollback() {
        let m = sample();
        assert!(m.passes_anti_rollback(None));
        assert!(m.passes_anti_rollback(Some(4)));
        assert!(!m.passes_anti_rollback(Some(5)));
        assert!(!m.passes_anti_rollback(Some(6)));
    }

    #[test]
    fn diff_detects_add_remove_rename_keep() {
        let stored = vec![
            StoredRelay {
                id: "eu-1".into(),
                url: RelayUrl::parse("wss://old-eu1.example").unwrap(),
            },
            StoredRelay {
                id: "gone".into(),
                url: RelayUrl::parse("wss://gone.example").unwrap(),
            },
            StoredRelay {
                id: "any".into(),
                url: RelayUrl::parse("wss://any.example").unwrap(),
            },
        ];
        let m = sample();
        let target = m.relays_for_region("default");
        let d = diff_relays(&stored, &target);
        assert_eq!(d.added.len(), 0);
        assert_eq!(
            d.kept.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["any"]
        );
        assert_eq!(d.renamed.len(), 1);
        assert_eq!(d.renamed[0].0, "eu-1");
        assert_eq!(d.renamed[0].1.as_str(), "wss://old-eu1.example");
        assert_eq!(d.renamed[0].2.as_str(), "wss://eu1.example");
        assert_eq!(d.removed.len(), 1);
        assert_eq!(d.removed[0].as_str(), "wss://gone.example");
        assert!(!d.is_empty());

        let again = diff_relays(
            &target
                .iter()
                .map(|r| StoredRelay {
                    id: r.id.clone(),
                    url: RelayUrl::parse(&r.url).unwrap(),
                })
                .collect::<Vec<_>>(),
            &target,
        );
        assert!(again.is_empty());
    }
}
