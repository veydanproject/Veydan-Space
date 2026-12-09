// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The key record of an account (internal/messenger-wire.md §3, «Запись
//! ключа (kind 10390)»; internal/pq-plan.md §3): the replaceable event in
//! which an account publishes its post-quantum public key. Here, not in
//! the runtime, because ingress classifies the events and must not depend
//! on the crate that applies them; the content is `veydan_pq::KeyRecord`.

/// Kind of the record: replaceable (NIP-01, 10000–19999), so a relay
/// keeps the newest one per key. Signed by the account's key; no tags.
pub const KIND_PQ_KEY: u16 = 10390;
