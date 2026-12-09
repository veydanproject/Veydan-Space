// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The direct websocket of a relay offers the hybrid post-quantum key
//! exchange first whatever provider the program that embeds the messenger
//! installed: a bot built on the SDK whose own code installed rustls's
//! ring first keeps it (`client_tls::install_ring_default` changes
//! nothing then), and the socket must not take it.
//!
//! This file is a process of its own, so it may install the default
//! provider of the process.

use client_tls::testing::{hybrid_server, serve};
use messenger_transport::ws::BridgedTransport;
use messenger_vlink::Net;
use nostr::types::Url;
use nostr_sdk::transport::websocket::WebSocketTransport;
use rustls::NamedGroup;

#[tokio::test(flavor = "multi_thread")]
async fn the_direct_socket_offers_the_hybrid_first_under_another_default_of_the_process() {
    // The embedding program was first: ring as rustls ships it, X25519 first.
    let _ = rustls::crypto::ring::default_provider().install_default();
    client_tls::install_ring_default();
    assert!(!client_tls::default_is_hybrid_first(), "the program's provider stands");

    let (addr, server) = serve(hybrid_server());
    let url = Url::parse(&format!("wss://127.0.0.1:{}", addr.port())).unwrap();
    // No bridge is configured: the way is direct.
    let transport = BridgedTransport::new(Net::new());
    let made = transport.connect(&url, None).await;
    assert!(made.is_err(), "the server on loopback has no certificate the roots know");
    let served = tokio::task::spawn_blocking(move || server.join().expect("the server")).await.unwrap();
    let hello = served.hello.expect("the server read a ClientHello");
    assert_eq!(hello.groups, client_tls::GROUPS.to_vec(), "the groups of the messenger, the hybrid first");
    assert_eq!(served.side.group, Some(NamedGroup::X25519MLKEM768), "agreed in one round trip");
    assert!(!served.side.retried);
}
