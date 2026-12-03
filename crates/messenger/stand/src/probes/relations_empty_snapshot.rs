// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Audit 2.1: the list of my relations read from a relay that is connected
//! but silent comes back empty, and a new device takes "nothing read" for
//! "the relay holds nothing": it owes the list, publishes its own empty
//! revision 1 dated now, and the relay, the list being addressable, puts it
//! in place of the real one. The phone lost, the key restored on a new one
//! on a bad line: every decision of the account is gone from the relay.
//!
//! Device `a` (key K) quietly adds `p` (no signal goes: the snapshot alone
//! carries it) and blocks `c`, waits for its list on the relay, and is
//! gone. Device `a2`, the same K in a new folder, starts behind a proxy
//! muted from its first frame and is let hear again after it. Correct: the
//! relay still holds a's list, and `a2` learns it.

use crate::probe::{Log, Outcome, Probe};
use crate::Stand;
use crate::{Device, Direction};
use async_trait::async_trait;
use messenger_runtime::DmAction;
use nostr::key::Keys;
use nostr::nips::nip44;
use nostr_sdk::prelude::{Event, Filter, Kind};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// `KIND_RELATIONS` and the `d` of the header (`relations_d(0)`).
const KIND_RELATIONS: u16 = 30078;
const HEADER_D: &str = "veydan.relations.v1";
/// How long `a` may take to put its list on the relay: `PUBLISH_AFTER`
/// (3 s) after each decision, and the outbox.
const PUBLISHED_WAIT: Duration = Duration::from_secs(30);
/// The longest the relay stays silent for `a2`: more than `WAIT_FOR_RELAY`
/// (5 s) plus `FETCH_PATIENCE` (5 s) plus `PUBLISH_AFTER` (3 s) of
/// runtime/src/relations.rs, so the whole start of the list is done in the
/// silence. Ended sooner once `a2` has published a header.
const MUTE_MAX: Duration = Duration::from_secs(20);
/// At least this long silent, whatever `a2` did.
const MUTE_MIN: Duration = Duration::from_secs(8);
/// How long `a2` has to learn the list once the relay speaks again.
const LEARN_WAIT: Duration = Duration::from_secs(60);

pub struct RelationsEmptySnapshot;

#[async_trait]
impl Probe for RelationsEmptySnapshot {
    fn name(&self) -> &str {
        "relations_empty_snapshot"
    }

    fn audit_ref(&self) -> &str {
        "DM-2.1"
    }

    fn about(&self) -> &str {
        "a new device of K starts on a silent relay: K's list on the relay stays, and the device learns it"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

/// The header of K's list as the relay holds it, read with K.
struct Header {
    id: String,
    created_at: u64,
    rev: u64,
    /// `[hex, letter, blocked, decided_at]` each (dm/src/snapshot.rs `Entry`).
    peers: Vec<Value>,
}

impl Header {
    /// Whether `hex` is there, with `letter` when one is given.
    fn has(&self, hex: &str, letter: Option<&str>, blocked: bool) -> bool {
        self.peers.iter().any(|e| {
            e[0].as_str() == Some(hex)
                && letter.is_none_or(|l| e[1].as_str() == Some(l))
                && (e[2].as_u64() == Some(1)) == blocked
        })
    }

    fn told(&self) -> String {
        format!(
            "rev {} with {} peers, created_at {}, id {}",
            self.rev,
            self.peers.len(),
            self.created_at,
            &self.id[..12]
        )
    }
}

async fn header(stand: &Stand, keys: &Keys) -> Option<Header> {
    let filter = Filter::new()
        .kind(Kind::from(KIND_RELATIONS))
        .author(keys.public_key())
        .identifier(HEADER_D);
    let event: Event = stand.relay().events(filter).await.into_iter().next()?;
    let plain = nip44::decrypt(keys.secret_key(), &keys.public_key(), &event.content).ok()?;
    let v: Value = serde_json::from_str(&plain).ok()?;
    Some(Header {
        id: event.id.to_hex(),
        created_at: event.created_at.as_secs(),
        rev: v["rev"].as_u64()?,
        peers: v["peers"].as_array().cloned().unwrap_or_default(),
    })
}

async fn relation(d: &Device, peer: &str) -> (String, bool) {
    match d.rt().dm_relation(peer).await {
        Ok(r) => (r.my_contact, r.blocked),
        Err(e) => (format!("error: {e}"), false),
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    let keys = Keys::generate();
    let (p_hex, c_hex) = (
        Keys::generate().public_key().to_hex(),
        Keys::generate().public_key().to_hex(),
    );

    log.step("a adds p quietly and blocks c");
    let mut a = stand.device("a", &keys).await?;
    a.rt()
        .contact_add(&p_hex, None)
        .await
        .map_err(|e| format!("a: add p: {e}"))?;
    a.rt()
        .dm_act(&c_hex, DmAction::Block)
        .await
        .map_err(|e| format!("a: block c: {e}"))?;

    log.step("a's list reaches the relay");
    a.wait_until(
        "its list with p and c on the relay",
        PUBLISHED_WAIT,
        || async {
            header(stand, &keys)
                .await
                .is_some_and(|h| h.has(&p_hex, Some("a"), false) && h.has(&c_hex, None, true))
        },
    )
    .await?;
    let before = header(stand, &keys).await.ok_or("a's header vanished")?;
    log.note("header_before", before.told());

    // The phone is lost: nothing of a is left to heal the relay.
    log.step("a is gone");
    a.stop().await;

    log.step("a2 starts on a silent relay");
    // What a2 publishes of its list is counted on the way to the relay by
    // a rule that never drops.
    let published = Arc::new(AtomicU64::new(0));
    let a2 = stand
        .device_with("a2", &keys, |proxy| {
            proxy.mute(true);
            let published = published.clone();
            proxy.drop_frames(
                Direction::ToRelay,
                Box::new(move |text| {
                    if sent_kind(text) == Some(KIND_RELATIONS as u64) {
                        published.fetch_add(1, Ordering::Relaxed);
                    }
                    false
                }),
            );
        })
        .await?;
    tokio::time::sleep(MUTE_MIN).await;
    let _ = a2
        .wait_until("a header of its own sent", MUTE_MAX - MUTE_MIN, || async {
            published.load(Ordering::Relaxed) > 0
        })
        .await;
    log.note(
        "a2_sent_30078_while_muted",
        published.load(Ordering::Relaxed),
    );
    log.note("a2_muted_frames", a2.proxy().counters().muted);

    log.step("the relay speaks again; a2 learns the list");
    a2.proxy().mute(false);
    let learned = a2
        .wait_until("p approved and c blocked", LEARN_WAIT, || async {
            relation(&a2, &p_hex).await.0 == "approved" && relation(&a2, &c_hex).await.1
        })
        .await;
    let (p_contact, _) = relation(&a2, &p_hex).await;
    let (_, c_blocked) = relation(&a2, &c_hex).await;
    log.note("a2_p_my_contact", p_contact.clone());
    log.note("a2_c_blocked", c_blocked);
    log.note("a2_sent_30078", published.load(Ordering::Relaxed));
    log.note(
        "a2_relations_known",
        format!("{:?}", a2.rt().dm().relations_known()),
    );

    log.step("the relay keeps a's list");
    let after = header(stand, &keys).await;
    log.note(
        "header_after",
        after.as_ref().map_or("none".into(), Header::told),
    );
    let replaced = match &after {
        None => Some("is gone".to_string()),
        Some(h) if h.id != before.id => Some(format!("was replaced by {}", h.told())),
        Some(_) => None,
    };
    match (replaced, learned) {
        (None, Ok(())) => Ok(()),
        (replaced, learned) => {
            let mut why = Vec::new();
            if let Some(r) = replaced {
                why.push(format!(
                    "K's list on the relay ({}) {r}, sent by a2 after its read of a silent relay came back empty",
                    before.told()
                ));
            }
            if learned.is_err() {
                why.push(format!(
                    "a2 never learned the list: p is {p_contact}, c blocked {c_blocked}"
                ));
            }
            Err(why.join("; "))
        }
    }
}

/// The kind of the event a device→relay `["EVENT", {…}]` frame carries.
fn sent_kind(text: &str) -> Option<u64> {
    if !text.starts_with("[\"EVENT\"") {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    v.get(1)?["kind"].as_u64()
}
