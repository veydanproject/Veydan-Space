// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Remote manifests: where the project publishes them, who signs them, and
//! how one is fetched.
//!
//! A remote manifest is always the signed event form, signed by the project
//! key pinned here. The places are tried in order and the first one that
//! answers with a valid, correctly signed manifest wins. HTTP is behind a
//! trait so tests never touch the network.

use crate::manifest::Manifest;
use async_trait::async_trait;
use messenger_core::{MessengerError, Result};
use std::time::Duration;

/// Public key (hex) of the project key that signs remote manifests.
pub const PROJECT_MANIFEST_PUBKEY: &str = "9a3df86b487832646de015da85813b568fe3419e5d3d7a6c9a234592a66c6871";

/// Where the project publishes the signed manifest, in the order tried: its
/// own hosts first (a host with the agent of vcloud serves `/manifest.json`),
/// then the repository of manifests on GitHub, which answers when the
/// project's own hosts are closed or have changed
/// (internal/vcloud-plan.md 3.3). A place with no manifest yet answers 404
/// and the next one is asked; the first signed one wins, so a new manifest
/// is laid at every place at once.
pub const MANIFEST_URLS: &[&str] = &[
    "https://eu-1-media.veydan.net/manifest.json",
    "https://us-1-media.veydan.net/manifest.json",
    "https://raw.githubusercontent.com/veydanproject/Veydan-Manifest/main/manifest.json",
];

/// A manifest is a few kilobytes; anything much larger is not one.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[async_trait]
pub trait ManifestFetcher: Send + Sync {
    /// Body at `url`, or an error.
    async fn fetch(&self, url: &str) -> Result<String>;
}

/// HTTPS fetcher: no redirects, short timeouts, bounded body.
pub struct HttpManifestFetcher {
    client: reqwest::Client,
}

impl HttpManifestFetcher {
    pub fn new() -> Result<Self> {
        Self::on(messenger_vlink::Net::global().clone())
    }

    /// The same, following the rule `net` instead of the one of the process
    /// (the manifest through a bridge for the shell, `messenger_runtime::net::ManifestBridge`).
    pub fn on(net: messenger_vlink::Net) -> Result<Self> {
        let client = messenger_http::builder_on(net, Duration::from_secs(5), Duration::from_secs(10))?
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("veydan-messenger")
            .build()
            .map_err(|e| MessengerError::Transport(e.to_string()))?;
        Ok(Self { client })
    }
}

#[async_trait]
impl ManifestFetcher for HttpManifestFetcher {
    async fn fetch(&self, url: &str) -> Result<String> {
        let mut resp = self.client.get(url).send().await.map_err(|e| MessengerError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(MessengerError::Transport(format!("http {}", resp.status())));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| MessengerError::Transport(e.to_string()))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_MANIFEST_BYTES {
                return Err(MessengerError::Invalid("manifest too large".into()));
            }
        }
        String::from_utf8(body).map_err(|_| MessengerError::Invalid("manifest is not utf-8".into()))
    }
}

/// The signed manifest through a bridge (internal/platform-spec.md 14.8):
/// the shell asks it so under the screen of a block of an update when the
/// project's places and GitHub are out of reach. A rule of its own
/// (`Net::new`, not the one of the process) sends the hosts of the
/// addresses it is made for through `bridges`, and nothing else; its door
/// to the bridge closes when this is dropped. Nothing of the messenger
/// starts for it.
pub struct ManifestBridge {
    net: messenger_vlink::Net,
    fetcher: HttpManifestFetcher,
}

impl ManifestBridge {
    pub async fn over(bridges: Vec<messenger_vlink::BridgeRef>, urls: &[String]) -> Result<Self> {
        let hosts: std::collections::BTreeSet<String> = urls
            .iter()
            .filter_map(|u| u.strip_prefix("https://"))
            .filter_map(|rest| rest.split(['/', '?', '#', ':']).next())
            .filter(|host| !host.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        let net = messenger_vlink::Net::new();
        net.configure(messenger_vlink::NetConfig { active: true, hosts, bridges })
            .await
            .map_err(|e| MessengerError::Transport(e.to_string()))?;
        let fetcher = HttpManifestFetcher::on(net.clone())?;
        Ok(Self { net, fetcher })
    }

    /// The body at `url`, through the bridge.
    pub async fn get(&self, url: &str) -> Result<String> {
        self.fetcher.fetch(url).await
    }

    /// Whether a request to `host` goes through the bridge.
    pub fn bridged(&self, host: &str) -> bool {
        self.net.route(host) == messenger_vlink::Route::Bridge
    }
}

impl Drop for ManifestBridge {
    fn drop(&mut self) {
        self.net.close();
    }
}

/// The URLs to try: the built-in ones, then the `http` sources the current
/// manifest names, lower `priority` first and the manifest's order among
/// equals, as for `storage`: one meaning of the word in the whole document.
/// Only `https://`, no duplicates.
pub fn candidate_urls(builtin: &[&str], current: Option<&Manifest>) -> Vec<String> {
    let mut urls: Vec<String> = builtin.iter().map(|u| u.to_string()).collect();
    if let Some(m) = current {
        let mut sources: Vec<_> = m
            .sources
            .iter()
            .filter_map(|s| match s {
                crate::manifest::ManifestSource::Http { url, priority, .. } => Some((*priority, url.clone())),
                _ => None,
            })
            .collect();
        sources.sort_by_key(|a| a.0);
        urls.extend(sources.into_iter().map(|(_, u)| u));
    }
    let mut seen = std::collections::BTreeSet::new();
    urls.retain(|u| u.starts_with("https://") && seen.insert(u.clone()));
    urls
}

/// Try `urls` in order; the first valid manifest signed by `pinned` wins:
/// the manifest, where it came from and the signed event itself, which is
/// what is kept. On failure the error lists what went wrong at each place.
pub async fn fetch_signed(fetcher: &dyn ManifestFetcher, urls: &[String], pinned: &str) -> Result<(Manifest, String, String)> {
    let mut errors = Vec::new();
    for url in urls {
        let parsed = match fetcher.fetch(url).await {
            Ok(body) if body.len() > MAX_MANIFEST_BYTES => Err(MessengerError::Invalid("manifest too large".into())),
            Ok(body) => Manifest::parse_signed(&body, Some(pinned)).map(|m| (m, body)),
            Err(e) => Err(e),
        };
        match parsed {
            Ok((m, body)) => return Ok((m, url.clone(), body)),
            Err(e) => errors.push(format!("{url}: {e}")),
        }
    }
    if errors.is_empty() {
        errors.push("no manifest address".into());
    }
    Err(MessengerError::Transport(errors.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{ManifestSource, EMBEDDED_MANIFEST_JSON};
    use nostr::key::Keys;
    use std::collections::HashMap;

    /// The manifest of a block through a bridge (platform-spec 14.8): only
    /// the hosts of its addresses go the bridge way, by a rule of its own
    /// that leaves the process's alone.
    #[tokio::test]
    async fn the_manifest_through_a_bridge_takes_only_its_own_hosts_there() {
        let bridge: messenger_vlink::BridgeRef = format!("198.51.100.9:8443#{}", "c".repeat(64)).parse().unwrap();
        let urls = vec![
            "https://eu-1-media.example.com/manifest.json".to_string(),
            "https://US-1-media.example.com:443/manifest.json".to_string(),
        ];
        let way = ManifestBridge::over(vec![bridge], &urls).await.unwrap();
        assert!(way.bridged("eu-1-media.example.com"));
        assert!(way.bridged("us-1-media.example.com"));
        assert!(!way.bridged("relay.example.com"));
        assert!(!messenger_vlink::Net::global().is_active(), "the rule of the process is not touched");
    }

    struct Fake(HashMap<String, Result<String>>);

    #[async_trait]
    impl ManifestFetcher for Fake {
        async fn fetch(&self, url: &str) -> Result<String> {
            match self.0.get(url) {
                Some(Ok(s)) => Ok(s.clone()),
                Some(Err(e)) => Err(MessengerError::Transport(e.to_string())),
                None => Err(MessengerError::Transport("http 404".into())),
            }
        }
    }

    fn signed(keys: &Keys, serial: u64) -> String {
        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.serial = serial;
        m.sign(keys).unwrap()
    }

    fn urls(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pinned_key_is_a_valid_public_key() {
        assert!(nostr::key::PublicKey::from_hex(PROJECT_MANIFEST_PUBKEY).is_ok());
        assert!(PROJECT_MANIFEST_PUBKEY.chars().any(|c| c != '0'), "a real key, not a placeholder");
    }

    #[tokio::test]
    async fn first_valid_signed_manifest_wins() {
        let project = Keys::generate();
        let pinned = project.public_key().to_hex();
        let fetcher = Fake(HashMap::from([
            ("https://a/m".to_string(), Ok(signed(&Keys::generate(), 9))),
            ("https://b/m".to_string(), Ok("not json".into())),
            ("https://c/m".to_string(), Ok(signed(&project, 7))),
            ("https://d/m".to_string(), Ok(signed(&project, 8))),
        ]));
        let (m, url, _) =
            fetch_signed(&fetcher, &urls(&["https://x/m", "https://a/m", "https://b/m", "https://c/m", "https://d/m"]), &pinned)
                .await
                .unwrap();
        assert_eq!((m.serial, url.as_str()), (7, "https://c/m"));
    }

    #[tokio::test]
    async fn every_failure_is_reported() {
        let project = Keys::generate();
        let fetcher = Fake(HashMap::from([
            ("https://a/m".to_string(), Ok(signed(&Keys::generate(), 9))),
            ("https://b/m".to_string(), Ok("x".repeat(MAX_MANIFEST_BYTES + 1))),
        ]));
        let err = fetch_signed(&fetcher, &urls(&["https://a/m", "https://b/m", "https://c/m"]), &project.public_key().to_hex())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("unexpected key"), "{err}");
        assert!(err.contains("too large"), "{err}");
        assert!(err.contains("404"), "{err}");
        assert!(fetch_signed(&fetcher, &[], "00").await.is_err());
    }

    #[test]
    fn candidates_are_builtin_then_sources_https_only_once() {
        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.sources = vec![
            ManifestSource::Http { url: "https://low/m".into(), regions: vec![], priority: 1 },
            ManifestSource::Http { url: "https://a/m".into(), regions: vec![], priority: 5 },
            ManifestSource::Http { url: "http://plain/m".into(), regions: vec![], priority: 9 },
            ManifestSource::Http { url: "https://high/m".into(), regions: vec![], priority: 9 },
        ];
        assert_eq!(
            candidate_urls(&["https://a/m", "https://b/m"], Some(&m)),
            urls(&["https://a/m", "https://b/m", "https://low/m", "https://high/m"])
        );
        assert_eq!(candidate_urls(MANIFEST_URLS, None).len(), MANIFEST_URLS.len());
    }

    #[tokio::test]
    async fn a_source_of_lower_priority_is_asked_first_as_storage_is() {
        let project = Keys::generate();
        let mut m = Manifest::parse_content(EMBEDDED_MANIFEST_JSON).unwrap();
        m.sources = vec![
            ManifestSource::Http { url: "https://spare/m".into(), regions: vec![], priority: 10 },
            ManifestSource::Http { url: "https://main/m".into(), regions: vec![], priority: 1 },
            ManifestSource::Http { url: "https://main-2/m".into(), regions: vec![], priority: 1 },
        ];
        let candidates = candidate_urls(&[], Some(&m));
        assert_eq!(candidates, urls(&["https://main/m", "https://main-2/m", "https://spare/m"]), "equal ones keep their order");
        // The spare keeps an old manifest, the main place the new one.
        let fetcher = Fake(HashMap::from([
            ("https://spare/m".to_string(), Ok(signed(&project, 3))),
            ("https://main/m".to_string(), Ok(signed(&project, 4))),
        ]));
        let (got, url, _) = fetch_signed(&fetcher, &candidates, &project.public_key().to_hex()).await.unwrap();
        assert_eq!((got.serial, url.as_str()), (4, "https://main/m"));
    }

    #[test]
    fn the_places_of_the_project_are_https_and_end_in_the_manifest() {
        // candidate_urls drops what is not https or is named twice: every
        // built-in place has to survive it.
        assert!(!MANIFEST_URLS.is_empty());
        assert_eq!(candidate_urls(MANIFEST_URLS, None), urls(MANIFEST_URLS));
        assert!(MANIFEST_URLS.iter().all(|u| u.ends_with("/manifest.json")));
    }
}
