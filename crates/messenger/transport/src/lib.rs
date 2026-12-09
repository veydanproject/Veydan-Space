// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Messenger network side.
//!
//! - `manifest`: the signed infrastructure manifest (relays, media servers,
//!   further sources, regions) with anti-rollback and region resolution.
//! - `pool`: `RelayPool`, the `core::Transport` implementation over
//!   `nostr-sdk`'s relay pool.
//!
//! This crate knows nothing about message types or storage. It receives
//! `Outbound`, emits `RawEvent`, and reports relay status.

pub mod manifest;
pub mod pool;
pub mod remote;
pub mod ws;

pub use manifest::{Manifest, ManifestMedia, ManifestPush, ManifestRelay, RelayChanges, EMBEDDED_MANIFEST_JSON};
pub use pool::{is_denial, relay_name, route_channels, AccessVerdict, Answered, Pick, ChannelRelays, ChannelRoutes, RelayAccess, RelayConfig, RelayLink, RelayPage, RelayPool, CHANNEL_SUB_PREFIX, DENIAL_PREFIXES};
pub use ws::BridgedTransport;
pub use remote::{HttpManifestFetcher, ManifestBridge, ManifestFetcher, MANIFEST_URLS, PROJECT_MANIFEST_PUBKEY};

/// Make sure the process has a TLS crypto provider. More than one rustls
/// backend can be linked (a host may bring its own); rustls then refuses
/// to pick one. A host that already installed a provider wins (the shell of
/// a product installs aws-lc-rs with the hybrid first,
/// `client_tls::install_default`), otherwise `ring` is installed with the
/// hybrid post-quantum key exchange of aws-lc-rs first
/// (`client_tls::ring_provider`), for whatever in the process names no
/// provider of its own. The websocket of a relay names its own, either way
/// (`ws`: `messenger_http::tls_config`), so a provider the host installed
/// without the hybrid does not reach it. Safe to call any number of times.
pub fn ensure_crypto_provider() {
    client_tls::install_ring_default();
}
