// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The crypto providers of the TLS a client of the project opens.
//!
//! Every handshake a product, the Bot SDK or the push process of Android
//! starts offers the hybrid post-quantum key exchange `X25519MLKEM768`
//! first: what is recorded today cannot be opened later by whoever gets a
//! quantum computer. rustls then sends two key shares in the first
//! ClientHello, the hybrid one and a classical X25519 one beside it, so a
//! server without ML-KEM picks X25519 in the same round trip, with no
//! HelloRetryRequest. Nothing of our own wire changes: only the groups the
//! ClientHello lists, and their order.
//!
//! Two providers, both with the groups [`GROUPS`] in this order:
//!
//! - [`provider`]: aws-lc-rs as rustls ships it, the hybrid moved first; the
//!   default of the process ([`install_default`]), which reqwest and the
//!   updater take (the websocket of a relay names its own configuration,
//!   `messenger_http::tls_config`, of [`ring_provider`]);
//! - [`ring_provider`]: ring's cipher suites, signature algorithms and
//!   random source, only the key exchange replaced. ML-KEM exists in rustls
//!   only in aws-lc-rs, so the hybrid is aws-lc-rs's; the rest stays ring's,
//!   so the ClientHello of the messenger (and of the TLS it speaks to a
//!   relay through a bridge) lists the signatures it always did, and no
//!   ML-DSA or P-521 that no browser sends.
//!
//! The order is written here, not taken from rustls's feature
//! `prefer-post-quantum`: a feature is unified across the whole tree, and
//! Notes or Pass would lose it the day nothing else asked for it.

use rustls::crypto::{aws_lc_rs, ring, CryptoProvider, SupportedKxGroup};

/// The names of the key exchange groups a client offers, in its order.
pub const GROUPS: [rustls::NamedGroup; 4] = [
    rustls::NamedGroup::X25519MLKEM768,
    rustls::NamedGroup::X25519,
    rustls::NamedGroup::secp256r1,
    rustls::NamedGroup::secp384r1,
];

/// aws-lc-rs, the hybrid first: the provider of the process.
pub fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![
            aws_lc_rs::kx_group::X25519MLKEM768,
            aws_lc_rs::kx_group::X25519,
            aws_lc_rs::kx_group::SECP256R1,
            aws_lc_rs::kx_group::SECP384R1,
        ],
        ..aws_lc_rs::default_provider()
    }
}

/// ring, the hybrid of aws-lc-rs first: ring's suites, signatures and
/// random source, ring's X25519, P-256 and P-384 after the hybrid.
pub fn ring_provider() -> CryptoProvider {
    let hybrid: &'static dyn SupportedKxGroup = aws_lc_rs::kx_group::X25519MLKEM768;
    CryptoProvider {
        kx_groups: vec![
            hybrid,
            ring::kx_group::X25519,
            ring::kx_group::SECP256R1,
            ring::kx_group::SECP384R1,
        ],
        ..ring::default_provider()
    }
}

/// Installs [`provider`] as the default of the process unless one is
/// installed already (the first wins in rustls; a second call changes
/// nothing). Called first thing by the shell of every product and by the
/// entries of the push process, before any handshake.
pub fn install_default() {
    if CryptoProvider::get_default().is_none() {
        let _ = provider().install_default();
    }
}

/// Installs [`ring_provider`] as the default of the process unless one is
/// installed already: the messenger outside a product (the Bot SDK, the
/// push process when the app is not up in it, the share extension of an
/// iPhone).
pub fn install_ring_default() {
    if CryptoProvider::get_default().is_none() {
        let _ = ring_provider().install_default();
    }
}

/// The groups of a provider by name, in its order.
pub fn group_names(provider: &CryptoProvider) -> Vec<rustls::NamedGroup> {
    provider.kx_groups.iter().map(|g| g.name()).collect()
}

/// Whether the default of the process offers the hybrid first.
pub fn default_is_hybrid_first() -> bool {
    CryptoProvider::get_default().is_some_and(|p| group_names(p) == GROUPS)
}

/// One line for the log of an entry of the process, said after the
/// install: whether the default offers the hybrid first, and the groups of
/// a provider that does not (one the program installed before the entry
/// ran stays, [`install_default`] changes nothing then).
pub fn default_line(entry: &str) -> String {
    line_of(entry, CryptoProvider::get_default().map(|p| p.as_ref()))
}

/// [`default_line`] of `provider`.
fn line_of(entry: &str, provider: Option<&CryptoProvider>) -> String {
    match provider {
        Some(p) if group_names(p) == GROUPS => format!("{entry}: TLS offers X25519MLKEM768 first"),
        Some(p) => format!("{entry}: TLS without X25519MLKEM768 first, the default of the process is another provider: {:?}", group_names(p)),
        None => format!("{entry}: no default TLS provider in the process"),
    }
}

#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
