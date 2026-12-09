// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The gift wraps a key of before opened (decision D21 of
//! internal/pq-plan.md): a wrap sealed to a key this device replaced still
//! opens, and nothing tells it from one sealed to the key of now. The
//! ingress counts each such wrap when it marks it seen, in one setting
//! ([`KEY_OPENED_EARLIER`]): how many, when the last came, from whom. A
//! peer from whom relays hide the new record of my account goes on
//! sealing to the replaced key; here that shows. Nothing on the wire
//! changes and nothing is refused for it.

use messenger_core::{PubKey, Result};
use messenger_store::{settings, Store};
use serde::{Deserialize, Serialize};

/// The setting: `{"count":…,"last_at":…,"last_sender":"<hex>"}`.
pub const KEY_OPENED_EARLIER: &str = "pq.opened_earlier";

/// What [`KEY_OPENED_EARLIER`] holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedEarlier {
    /// The wraps a key of before opened, since this device keeps count.
    pub count: u64,
    /// When the last one was marked seen (seconds).
    pub last_at: i64,
    /// The signer of its seal (hex): who sealed to the key of before.
    pub last_sender: String,
}

/// What is counted; `None` while nothing was. A value that does not read
/// counts as none.
pub async fn read(store: &Store) -> Result<Option<OpenedEarlier>> {
    Ok(settings::get(store, KEY_OPENED_EARLIER).await?.and_then(|s| serde_json::from_str(&s).ok()))
}

/// One more wrap a key of before opened, from `sender`, marked seen `at`.
pub async fn note(store: &Store, sender: &PubKey, at: i64) -> Result<()> {
    let mut now = read(store).await?.unwrap_or_default();
    now.count = now.count.saturating_add(1);
    now.last_at = at;
    now.last_sender = sender.as_hex().to_string();
    let json = serde_json::to_string(&now).map_err(|e| messenger_core::MessengerError::Storage(e.to_string()))?;
    settings::set(store, KEY_OPENED_EARLIER, &json).await
}
