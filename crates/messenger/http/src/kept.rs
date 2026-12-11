// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Clients whose connections are kept between requests: for requests that
//! come in runs to one server of the project (Veydan Cloud: the objects of
//! the vault go eight at once, one after another), where a new TCP and TLS
//! connection for each would cost more than the request.
//!
//! One client per host, timeouts and signer ([`Kept::client`]), built as
//! [`crate::builder_on`] builds one (the same TLS, the same way through a
//! bridge, the same redirects) and kept for the process. What it keeps:
//!
//! - **The way.** A kept connection goes the way it was opened. A client is
//!   kept only while the rule stands as it was when it was built (the
//!   generation of [`Net::changes`] and the door of the host's bridge): at
//!   any change the next request takes a new client, so that no connection
//!   carries a request another way than the rule says now. A request made
//!   again by [`crate::following_route`] asks for its client again.
//! - **The signer.** A connection and its TLS sessions are of one account:
//!   whoever signs the requests (`whose`) has clients of their own, and a
//!   request of another account never goes over them.
//! - **Idle connections** are closed after [`IDLE`], at most
//!   [`IDLE_PER_HOST`] of them per host, so that nothing is held open on a
//!   phone between runs. A client no request asked for in [`UNUSED`] goes
//!   at the next request.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use messenger_core::{MessengerError, Result};
use messenger_vlink::Net;

/// How long a kept connection waits for the next request. Shorter than the
/// keep-alive of the servers of the project (nginx: 75 s), so the client
/// closes first and a request never goes out on a connection the server is
/// closing.
pub const IDLE: Duration = Duration::from_secs(30);

/// The idle connections kept per host: as many as requests go at once to
/// one host (the carry of sync: eight objects in flight).
pub const IDLE_PER_HOST: usize = 8;

/// A client no request asked for so long is let go at the next request.
pub const UNUSED: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    host: String,
    connect: Duration,
    total: Duration,
    whose: String,
}

struct Entry {
    client: reqwest::Client,
    /// The generation of the rule it was built under.
    generation: u64,
    /// The proxy of its host then (`None`: directly).
    way: Option<String>,
    used: Instant,
}

/// The kept clients of one rule of the way ([`Net`]).
pub struct Kept {
    net: Net,
    clients: Mutex<HashMap<Key, Entry>>,
    built: AtomicUsize,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Kept {
    /// The kept clients of the process, under its rule ([`Net::global`]).
    pub fn global() -> &'static Kept {
        static GLOBAL: OnceLock<Kept> = OnceLock::new();
        GLOBAL.get_or_init(|| Kept::on(Net::global().clone()))
    }

    /// Kept clients of their own, following the rule `net`.
    pub fn on(net: Net) -> Self {
        Self {
            net,
            clients: Mutex::new(HashMap::new()),
            built: AtomicUsize::new(0),
        }
    }

    /// The client for requests to `host` with these timeouts, signed by
    /// `whose` (the key of the signer; empty for requests nobody signs):
    /// the one kept while the rule stands as it was built under, a new one
    /// otherwise. Asked for at every request and every attempt of one.
    pub fn client(
        &self,
        host: &str,
        connect: Duration,
        total: Duration,
        whose: &str,
    ) -> Result<reqwest::Client> {
        let host = host.to_ascii_lowercase();
        // The generation before the way: a change between the two leaves a
        // client that the next request finds stale, never one kept by a
        // generation whose way it does not go.
        let generation = *self.net.changes().borrow();
        let way = self.net.socks_url(&host);
        let now = Instant::now();
        let key = Key {
            host,
            connect,
            total,
            whose: whose.to_string(),
        };
        // Built under the lock: requests that start together share one.
        let mut clients = guard(&self.clients);
        clients.retain(|_, e| {
            e.generation == generation && now.saturating_duration_since(e.used) < UNUSED
        });
        if let Some(entry) = clients.get_mut(&key) {
            if entry.way == way {
                entry.used = now;
                return Ok(entry.client.clone());
            }
        }
        let client = crate::builder_on(self.net.clone(), connect, total)?
            .pool_max_idle_per_host(IDLE_PER_HOST)
            .pool_idle_timeout(IDLE)
            .build()
            .map_err(|e| MessengerError::Transport(e.to_string()))?;
        self.built.fetch_add(1, Ordering::Relaxed);
        clients.insert(
            key,
            Entry {
                client: client.clone(),
                generation,
                way,
                used: now,
            },
        );
        Ok(client)
    }

    /// How many clients were built: what was not kept.
    pub fn built(&self) -> usize {
        self.built.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_vlink::NetConfig;
    use std::collections::BTreeSet;

    const SECOND: Duration = Duration::from_secs(1);

    #[tokio::test]
    async fn a_client_is_kept_for_its_host_its_timeouts_and_its_signer() {
        let kept = Kept::on(Net::new());
        kept.client("Vault.Example", SECOND, SECOND, "a1").unwrap();
        kept.client("vault.example", SECOND, SECOND, "a1").unwrap();
        assert_eq!(
            kept.built(),
            1,
            "the same host, the same signer: one client"
        );
        kept.client("media.example", SECOND, SECOND, "a1").unwrap();
        assert_eq!(kept.built(), 2, "another host");
        kept.client("vault.example", SECOND, 2 * SECOND, "a1")
            .unwrap();
        assert_eq!(kept.built(), 3, "other timeouts");
        kept.client("vault.example", SECOND, SECOND, "b2").unwrap();
        assert_eq!(
            kept.built(),
            4,
            "another account never takes the client of the first"
        );
        kept.client("vault.example", SECOND, SECOND, "").unwrap();
        assert_eq!(kept.built(), 5, "nor does a request nobody signs");
        kept.client("vault.example", SECOND, SECOND, "a1").unwrap();
        kept.client("vault.example", SECOND, SECOND, "b2").unwrap();
        assert_eq!(kept.built(), 5, "each kept its own");
    }

    #[tokio::test]
    async fn a_change_of_the_rule_lets_every_kept_client_go() {
        let net = Net::new();
        let kept = Kept::on(net.clone());
        kept.client("vault.example", SECOND, SECOND, "a1").unwrap();
        kept.client("media.example", SECOND, SECOND, "a1").unwrap();
        assert_eq!(kept.built(), 2);
        net.configure(NetConfig {
            active: true,
            hosts: BTreeSet::from(["vault.example".to_string()]),
            bridges: Vec::new(),
        })
        .await
        .unwrap();
        kept.client("vault.example", SECOND, SECOND, "a1").unwrap();
        kept.client("media.example", SECOND, SECOND, "a1").unwrap();
        assert_eq!(
            kept.built(),
            4,
            "built anew under the new rule, whichever host it named"
        );
        kept.client("vault.example", SECOND, SECOND, "a1").unwrap();
        assert_eq!(kept.built(), 4, "and kept again");
    }
}
