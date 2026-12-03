// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The relay of a stand: nostr-sdk's local relay over a database the stand
//! holds too.
//!
//! A probe reads what the relay keeps and deletes from it as a relay's term
//! would (`delete`): the relay answers every later REQ from the same
//! database, so a deleted event is gone for every device, as on eu-2 after
//! `RELAY_RETENTION_DAYS`. A deletion here is not a tombstone: the same
//! event published again is taken again, as by a real relay after its term.
//! Subscriptions already live keep what was sent to them before.

use nostr_memory::MemoryDatabase;
use nostr_sdk::local_relay::{LocalRelay, LocalRelayBuilder};
use nostr_sdk::prelude::{Event, Filter, Kind, NostrDatabase};
use std::sync::Arc;

pub struct StandRelay {
    relay: LocalRelay,
    db: Arc<MemoryDatabase>,
    url: String,
}

impl StandRelay {
    /// A relay with the defaults of the relay of the tests.
    pub async fn start() -> Self {
        Self::start_with(|b| b).await
    }

    /// A relay whose builder `shape` changes (a write or query policy, a
    /// rate limit); the database is the stand's whatever `shape` does.
    pub async fn start_with(shape: impl Fn(LocalRelayBuilder) -> LocalRelayBuilder) -> Self {
        let db = Arc::new(MemoryDatabase::unbounded());
        let relay = {
            let db = db.clone();
            messenger_testkit::local_relay_with(move || {
                shape(LocalRelay::builder()).database(db.clone())
            })
            .await
        };
        let url = relay
            .url()
            .await
            .as_str_without_trailing_slash()
            .to_string();
        Self { relay, db, url }
    }

    /// The URL devices would use directly; a device of the stand talks to
    /// its proxy instead (`Proxy::url`).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The relay itself, for what the stand does not wrap.
    pub fn local(&self) -> &LocalRelay {
        &self.relay
    }

    /// The events the relay holds that `filter` matches, newest first.
    pub async fn events(&self, filter: Filter) -> Vec<Event> {
        match self.db.query(filter).await {
            Ok(set) => {
                let mut events: Vec<Event> = set.into_iter().collect();
                events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                events
            }
            Err(e) => {
                eprintln!("stand relay: query failed: {e}");
                Vec::new()
            }
        }
    }

    /// Deletes what `filter` matches, as the term of a relay does. An empty
    /// filter matches everything.
    pub async fn delete(&self, filter: Filter) {
        if let Err(e) = self.db.delete(filter).await {
            eprintln!("stand relay: delete failed: {e}");
        }
    }

    /// How many events of `kind` the relay holds.
    pub async fn count(&self, kind: u16) -> usize {
        self.db
            .count(Filter::new().kind(Kind::from(kind)))
            .await
            .unwrap_or(0)
    }

    /// Puts `event` in as if a client had published it, and tells the live
    /// subscriptions: an event made by the probe (a backdated one, one of a
    /// stranger) reaches the devices as any other.
    pub async fn publish(&self, event: Event) -> Result<(), String> {
        self.relay
            .add_event(event)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub fn shutdown(&self) {
        self.relay.shutdown();
    }
}

impl Drop for StandRelay {
    fn drop(&mut self) {
        self.relay.shutdown();
    }
}
