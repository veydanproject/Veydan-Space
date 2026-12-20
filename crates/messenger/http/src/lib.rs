// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! HTTPS client factory for the messenger.
//!
//! The TLS setup is explicit instead of inherited from the process:
//!
//! - **Roots** are the bundled Mozilla set. The platform verifier needs a
//!   JNI context on Android that a library cannot count on, and a bundled
//!   set behaves the same on every system.
//! - **Crypto provider** is `ring` with the hybrid post-quantum key
//!   exchange of aws-lc-rs first (`client_tls::ring_provider`: ring's
//!   suites and signatures, the groups X25519MLKEM768, X25519, P-256,
//!   P-384), named explicitly, so a host that installed another default
//!   (or none) changes nothing here.
//!
//! The way a request takes is decided per host, at the moment it connects:
//! a server of the project goes through a bridge while bridges are in use
//! (`messenger-vlink`), everything else goes directly. So a client built
//! here follows a change of that rule without being rebuilt:
//!
//! - no connection is kept for a later request: each one takes the way the
//!   rule says at that moment (requests here are few and large, a
//!   connection more costs nothing worth keeping). Requests that come in
//!   runs to one host take a client of [`Kept`] instead, which keeps them
//!   and is let go at every change of the rule;
//! - a redirect may not lead a request that went through a bridge to a
//!   host the rule sends directly;
//! - a request under way when the way of its host changes is given up and
//!   made again, see [`following_route`].
//!
//! The system's own proxy settings are not looked at.
//!
//! An address someone else wrote (a link, a picture, a NIP-05 domain, the
//! server of an attachment) is asked only on the open internet: see
//! [`target`] and [`public_builder`].
//!
//! How a request proves who is asking (NIP-98), for every server that asks
//! it (a push server, the access API of a private server): [`nip98`].
//!
//! A request cut when it stops moving rather than when it is slow (the
//! objects of the vault): [`idle`].

pub mod idle;
pub mod kept;
pub mod nip98;
pub mod target;

pub use kept::Kept;
pub use target::{is_public, Target};

use messenger_core::{MessengerError, Result};
use messenger_vlink::{Net, Route};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// Redirects one request may follow.
const MAX_REDIRECTS: usize = 10;
/// How many times a request is made again because its way changed.
const MAX_RESTARTS: usize = 3;

/// TLS as the messenger speaks it to a server: bundled roots, `ring` with
/// the hybrid post-quantum key exchange first (an X25519 share beside it,
/// so a server without ML-KEM answers in the same round trip).
/// No ALPN is set; whoever uses the config for a protocol names it.
pub fn tls_config() -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(client_tls::ring_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| MessengerError::Crypto(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// A builder with TLS, timeouts and the way through a bridge set; callers
/// add what is specific to them (redirect policy, user agent).
pub fn builder(connect: Duration, total: Duration) -> Result<reqwest::ClientBuilder> {
    builder_on(Net::global().clone(), connect, total)
}

/// The same, following the rule `net` instead of the one of the process.
pub fn builder_on(net: Net, connect: Duration, total: Duration) -> Result<reqwest::ClientBuilder> {
    made(net, connect, total, None)
}

/// A builder for an address someone else wrote: every redirect is checked
/// as the first address was ([`Target::parse`], at most `max_redirects`
/// of them), and a name is asked only when it resolves to the open
/// internet ([`PublicOnly`]). The first address is the caller's to check
/// with [`Target::parse`]: an address written as a number never goes to
/// a resolver.
pub fn public_builder(connect: Duration, total: Duration, max_redirects: usize) -> Result<reqwest::ClientBuilder> {
    public_builder_on(Net::global().clone(), connect, total, max_redirects)
}

/// The same, following the rule `net`.
pub fn public_builder_on(net: Net, connect: Duration, total: Duration, max_redirects: usize) -> Result<reqwest::ClientBuilder> {
    Ok(made(net, connect, total, Some(max_redirects))?.dns_resolver(Arc::new(PublicOnly)))
}

/// `public`: the redirects of an address someone else wrote, at most so
/// many.
fn made(net: Net, connect: Duration, total: Duration, public: Option<usize>) -> Result<reqwest::ClientBuilder> {
    // `socks5h`: the name goes to the door as it is, so no resolver of this
    // machine is asked about a server that is reached through a bridge.
    let rule = net.clone();
    let way = reqwest::Proxy::custom(move |url| url.host_str().and_then(|host| rule.socks_url(host)));
    // A server of the project that redirects somewhere else would take the
    // request off the bridge.
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        match public {
            Some(max) if attempt.previous().len() >= max => return attempt.error("preview_too_many_redirects"),
            Some(_) if Target::parse(attempt.url().as_str()).is_err() => return attempt.error("preview_private_host"),
            Some(_) => {}
            None if attempt.previous().len() > MAX_REDIRECTS => return attempt.error("too many redirects"),
            None => {}
        }
        let bridged = |url: &reqwest::Url| url.host_str().is_some_and(|h| net.route(h) == Route::Bridge);
        if attempt.previous().iter().any(bridged) && !bridged(attempt.url()) {
            return attempt.error("a redirect would leave the bridge");
        }
        attempt.follow()
    });
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls_config()?)
        .proxy(way)
        .redirect(redirects)
        .pool_max_idle_per_host(0)
        .connect_timeout(connect)
        .timeout(total))
}

/// Resolves a name and drops every address that is not on the open
/// internet. A name with none left is refused (`preview_private_host`).
pub struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let open: Vec<SocketAddr> = found.filter(|a| is_public(a.ip())).collect();
            if open.is_empty() {
                return Err("preview_private_host".into());
            }
            let addrs: Addrs = Box::new(open.into_iter());
            Ok(addrs)
        })
    }
}

/// The way of the request's host changed while it was under way, more
/// often than it is worth making it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteChanged;

impl std::fmt::Display for RouteChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the way to the server changed")
    }
}

/// Makes a request to `host` with `attempt`, and makes it again when the
/// way to that host changes while it is under way: a file that went out
/// directly and stalled goes out through the bridge as soon as bridges are
/// turned on, instead of waiting out its timeout on a way nobody uses.
/// Changes that leave this host's way as it was interrupt nothing.
pub async fn following_route<T, F, Fut>(host: &str, attempt: F) -> std::result::Result<T, RouteChanged>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = T>,
{
    following_route_on(Net::global(), host, attempt).await
}

/// The same, under the rule `net`.
pub async fn following_route_on<T, F, Fut>(net: &Net, host: &str, mut attempt: F) -> std::result::Result<T, RouteChanged>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = T>,
{
    for _ in 0..=MAX_RESTARTS {
        // Watched before the request starts, so that no change slips by.
        let mut changes = net.changes();
        changes.mark_unchanged();
        let way = net.route(host);
        let request = attempt();
        tokio::pin!(request);
        loop {
            tokio::select! {
                out = &mut request => return Ok(out),
                seen = changes.changed() => {
                    if seen.is_err() {
                        // The rule is gone: nothing will change any more.
                        return Ok(request.await);
                    }
                    if net.route(host) != way {
                        // Given up; the next round takes the new way.
                        break;
                    }
                }
            }
        }
    }
    Err(RouteChanged)
}

/// A client with the given connect and total timeouts.
pub fn client(connect: Duration, total: Duration) -> Result<reqwest::Client> {
    builder(connect, total)?.build().map_err(|e| MessengerError::Transport(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_builds_without_a_process_default_provider() {
        let c = client(Duration::from_secs(1), Duration::from_secs(2));
        assert!(c.is_ok(), "{:?}", c.err());
        let p = public_builder(Duration::from_secs(1), Duration::from_secs(2), 3).and_then(|b| b.build().map_err(|e| MessengerError::Transport(e.to_string())));
        assert!(p.is_ok(), "{:?}", p.err());
    }

    /// The ClientHello of the messenger with its own roots: the groups
    /// are the hybrid first, the signatures and the suites those ring
    /// alone gave; the server agrees on the hybrid (the client then stops
    /// at the certificate of the test server, which no root signs).
    #[test]
    fn the_tls_of_the_messenger_offers_the_hybrid_first_and_lists_what_ring_did() {
        use client_tls::testing::{handshake, hybrid_server};
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let ring_alone = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let (client, server) = handshake(tls_config().unwrap(), hybrid_server());
        let (_, before) = handshake(ring_alone, hybrid_server());
        assert!(client.outcome.is_err(), "no root signs the test server");
        assert_eq!(server.side.group, Some(rustls::NamedGroup::X25519MLKEM768));
        assert_eq!(client.group, Some(rustls::NamedGroup::X25519MLKEM768));
        let (hello, before) = (server.hello.unwrap(), before.hello.unwrap());
        assert_eq!(hello.groups, client_tls::GROUPS);
        assert_eq!(hello.signature_schemes, before.signature_schemes);
        assert_eq!(hello.cipher_suites, before.cipher_suites);
    }

    #[test]
    fn the_tls_of_the_messenger_agrees_on_x25519_with_a_classical_server_in_one_round_trip() {
        use client_tls::testing::{classical_server, handshake, hybrid_server, trusting};
        let (client, server) = handshake(trusting(tls_config().unwrap()), classical_server());
        assert_eq!(client.outcome, Ok(()));
        assert_eq!(server.side.group, Some(rustls::NamedGroup::X25519));
        assert!(!client.retried && !server.side.retried, "no HelloRetryRequest");
        let (client, _) = handshake(trusting(tls_config().unwrap()), hybrid_server());
        assert_eq!((client.outcome, client.group), (Ok(()), Some(rustls::NamedGroup::X25519MLKEM768)));
    }

    /// A request of a client of [`builder`] goes out with that TLS.
    #[tokio::test]
    async fn a_request_of_the_messenger_offers_the_hybrid_first() {
        let (addr, server) = client_tls::testing::serve(client_tls::testing::hybrid_server());
        let c = builder_on(Net::new(), Duration::from_secs(5), Duration::from_secs(10)).unwrap().build().unwrap();
        assert!(c.get(format!("https://{addr}/")).send().await.is_err(), "no root signs the test server");
        let server = tokio::task::spawn_blocking(move || server.join().unwrap()).await.unwrap();
        assert_eq!(server.side.group, Some(rustls::NamedGroup::X25519MLKEM768));
        assert_eq!(server.hello.unwrap().groups, client_tls::GROUPS);
    }

    #[tokio::test]
    async fn a_name_that_leads_inside_is_not_resolved() {
        let name: Name = "localhost".parse().unwrap();
        let err = PublicOnly.resolve(name).await.err().expect("localhost is this machine");
        assert!(err.to_string().contains("preview_private_host"), "{err}");
    }

    /// A public address that redirects inside is not followed there.
    #[tokio::test]
    async fn a_redirect_inside_is_not_followed() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let inside = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(200)).mount(&inside).await;
        let outside = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", format!("{}/secret", inside.uri())))
            .mount(&outside)
            .await;
        // The first address is the caller's to check; the client alone
        // is asked here, as if it had passed.
        let c = public_builder_on(Net::new(), Duration::from_secs(2), Duration::from_secs(4), 3).unwrap().build().unwrap();
        let err = c.get(outside.uri()).send().await.unwrap_err();
        let mut text = String::new();
        let mut source: Option<&dyn std::error::Error> = Some(&err);
        while let Some(s) = source {
            text += &s.to_string();
            source = s.source();
        }
        assert!(text.contains("preview_private_host"), "{text}");
        assert!(inside.received_requests().await.unwrap().is_empty(), "nothing reached the inside");
    }
}
