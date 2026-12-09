// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

use super::*;
use crate::testing::{classical_server, client, handshake, hybrid_server, p256_server};
use rustls::NamedGroup;

fn both() -> [(&'static str, CryptoProvider); 2] {
    [("aws-lc-rs", provider()), ("ring", ring_provider())]
}

#[test]
fn both_providers_list_the_hybrid_first_and_x25519_right_after_it() {
    for (name, p) in both() {
        assert_eq!(group_names(&p), GROUPS, "{name}");
    }
}

/// The ClientHello of the messenger changes in its groups alone: the suites
/// and the signatures stay ring's (no ML-DSA, no P-521).
#[test]
fn the_ring_provider_keeps_the_suites_and_the_signatures_of_ring() {
    let ours = ring_provider();
    let ring = rustls::crypto::ring::default_provider();
    let suites = |p: &CryptoProvider| {
        p.cipher_suites
            .iter()
            .map(|s| s.suite())
            .collect::<Vec<_>>()
    };
    assert_eq!(suites(&ours), suites(&ring));
    assert_eq!(
        ours.signature_verification_algorithms.supported_schemes(),
        ring.signature_verification_algorithms.supported_schemes()
    );

    let (_, with) = handshake(client(ours), hybrid_server());
    let (_, before) = handshake(client(ring), hybrid_server());
    let (with, before) = (with.hello.expect("a hello"), before.hello.expect("a hello"));
    assert_eq!(with.signature_schemes, before.signature_schemes);
    assert_eq!(with.cipher_suites, before.cipher_suites);
    assert_eq!(
        before.groups,
        [
            NamedGroup::X25519,
            NamedGroup::secp256r1,
            NamedGroup::secp384r1
        ]
    );
    assert_eq!(with.groups, GROUPS);
}

#[test]
fn a_server_that_knows_the_hybrid_agrees_on_it() {
    for (name, p) in both() {
        let (client, server) = handshake(client(p), hybrid_server());
        assert_eq!(client.outcome, Ok(()), "{name}");
        assert_eq!(server.side.outcome, Ok(()), "{name}");
        assert_eq!(client.group, Some(NamedGroup::X25519MLKEM768), "{name}");
        assert_eq!(
            server.side.group,
            Some(NamedGroup::X25519MLKEM768),
            "{name}"
        );
        assert!(!client.retried && !server.side.retried, "{name}");
    }
}

/// The X25519 share sent beside the hybrid one is taken at once.
#[test]
fn a_server_without_ml_kem_agrees_on_x25519_in_one_round_trip() {
    for (name, p) in both() {
        let (client, server) = handshake(client(p), classical_server());
        assert_eq!(client.outcome, Ok(()), "{name}");
        assert_eq!(server.side.outcome, Ok(()), "{name}");
        assert_eq!(client.group, Some(NamedGroup::X25519), "{name}");
        assert_eq!(server.side.group, Some(NamedGroup::X25519), "{name}");
        assert!(
            !client.retried && !server.side.retried,
            "no HelloRetryRequest ({name})"
        );
    }
}

/// The check above would see a HelloRetryRequest: a server of P-256 alone
/// sends one, and the handshake still ends.
#[test]
fn a_server_of_p256_alone_asks_again_and_the_handshake_still_ends() {
    for (name, p) in both() {
        let (client, server) = handshake(client(p), p256_server());
        assert_eq!(client.outcome, Ok(()), "{name}");
        assert_eq!(server.side.group, Some(NamedGroup::secp256r1), "{name}");
        assert!(client.retried && server.side.retried, "{name}");
    }
}

/// The only test of this binary that touches the default of the process.
#[test]
fn the_default_of_the_process_offers_the_hybrid_first() {
    install_default();
    install_ring_default();
    assert!(default_is_hybrid_first());
    let default = CryptoProvider::get_default().expect("installed");
    assert_eq!(
        default
            .signature_verification_algorithms
            .supported_schemes(),
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes(),
        "the first one installed stays: aws-lc-rs"
    );
    assert_eq!(default_line("test"), "test: TLS offers X25519MLKEM768 first");
}

/// The line of an entry names a provider without the hybrid first, and
/// its groups: one an embedding program installed before the entry ran.
#[test]
fn the_line_of_an_entry_names_another_provider_and_its_groups() {
    let ring = rustls::crypto::ring::default_provider();
    assert_eq!(
        line_of("shell", Some(&ring)),
        "shell: TLS without X25519MLKEM768 first, the default of the process is another provider: [X25519, secp256r1, secp384r1]"
    );
    assert_eq!(line_of("shell", None), "shell: no default TLS provider in the process");
    assert_eq!(line_of("shell", Some(&ring_provider())), "shell: TLS offers X25519MLKEM768 first");
}
