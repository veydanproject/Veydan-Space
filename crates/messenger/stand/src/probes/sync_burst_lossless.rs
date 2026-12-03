// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Audit §4.2: what a Negentropy catch-up brings reaches the ingress only
//! through the pool's forwarder, which reads nostr-sdk's broadcast (it
//! skips what it lagged behind) and waits on a bounded channel to the
//! ingress; the client has no database, so `reconcile` hands nothing over
//! itself. A burst bigger than those buffers is lost, and the catch-up
//! reports success all the same: until the next start (which names the
//! gap again while it is inside the window of the cursor) the device
//! lacks it.
//!
//! A group's catch-up is the burst: its filter has no limit, so a night of
//! a busy group comes in one reconciliation. (The inbox's catch-up asks
//! for `DM_HISTORY_LIMIT` = 2000 wraps at most, and with dm-live's 500
//! that stays under the buffers: 2000 wraps by one relay or three came
//! whole.) b is offline while a writes the burst into the group; the probe
//! takes a's signed events from its outbox and stores them on the relay
//! itself, past the relay's limit of 60 events a minute a connection. b
//! starts again and must hold every text.

use crate::probe::{ensure, Log, Outcome, Probe};
use crate::proxy::Direction;
use crate::{Device, Stand};
use async_trait::async_trait;
use messenger_runtime::{GroupKind, GroupView};
use messenger_store::{events_raw, messages, outbox};
use nostr::key::Keys;
use nostr_sdk::prelude::{Event, Filter, Kind, SingleLetterTag};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
/// The burst: more than the forwarder's buffers hold (1024 events in the
/// channel to the ingress, 4096 notifications in the broadcast, two an
/// event).
const BURST: usize = 6000;
/// How long b may take to hold the burst once started, at the least.
const SETTLE: Duration = Duration::from_secs(120);
/// No new row for this long after the catch-up: nothing more is coming.
const STILL: Duration = Duration::from_secs(20);
const KIND_GROUP_EVENT: u16 = 9;
const PREFIX: &str = "burst ";

pub struct SyncBurstLossless;

#[async_trait]
impl Probe for SyncBurstLossless {
    fn name(&self) -> &str {
        "sync_burst_lossless"
    }

    fn audit_ref(&self) -> &str {
        "NET-4.2"
    }

    fn about(&self) -> &str {
        "b offline while a writes 6000 texts into their group; b's catch-up must bring every one"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

/// Frames seen on b's proxy, counted by rules that drop nothing.
#[derive(Default)]
struct Seen {
    neg_open: AtomicU64,
    neg_err: AtomicU64,
    live: AtomicU64,
    other: AtomicU64,
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    let n = BURST;
    log.note("burst", n);

    log.step("a makes a group, b joins by the link");
    let mut a = stand.device("a", &Keys::generate()).await?;
    let mut b = stand.device("b", &Keys::generate()).await?;
    let g = a
        .rt()
        .group_create(GroupKind::Public, "Burst", "", true, None)
        .await
        .map_err(|e| format!("a: create: {e}"))?;
    let (gid, chat) = (g.id.clone(), g.chat_id.clone());
    let link = g.link.clone().ok_or("a: the owner got no link")?;
    b.rt()
        .group_open_link(&link_for(&link, b.proxy().url()), "")
        .await
        .map_err(|e| format!("b: open the link: {e}"))?;
    b.wait_until("joined", WAIT, || async {
        view(&b, &gid)
            .await
            .is_some_and(|v| v.membership == "joined" && v.members.len() >= 2)
    })
    .await?;
    a.wait_until("b a member", WAIT, || async {
        view(&a, &gid).await.is_some_and(|v| v.members.len() >= 2)
    })
    .await?;
    a.rt()
        .group_send_text(&gid, "hello", None)
        .await
        .map_err(|e| format!("a: send: {e}"))?;
    b.wait_until("a's first text", WAIT, || async {
        texts(&b, &chat).await.iter().any(|t| t == "hello")
    })
    .await?;

    log.step("b goes offline");
    b.stop().await;

    log.step("a writes the burst");
    let started = Instant::now();
    write_burst(stand, &mut a, &gid, &chat, n).await?;
    log.note("written_ms", started.elapsed().as_millis() as u64);
    let on_relay = stand.relay().events(group_filter(&gid)).await.len();
    log.note("on_relay", on_relay);
    ensure(
        on_relay >= n,
        format!("the relay holds {on_relay} events of the group, the burst was {n}"),
    )?;

    // nostr-sdk's local relay ends a REQ by ids that it answered in full
    // with `CLOSED ""` after the EOSE; vrelay and strfry do not. nostr-sdk's
    // sync reuses one id for its batches, so that late CLOSED ends the
    // sync at its second batch ("subscription ID already exists") and the
    // catch-up falls back to a plain REQ the relay cuts at 500.
    b.proxy().drop_frames(
        Direction::ToClient,
        Box::new(|t| t.starts_with("[\"CLOSED\"") && t.ends_with(",\"\"]")),
    );
    let seen = count_frames(&b);
    let events_before = b.proxy().counters().events_to_client;

    log.step("b starts again and catches up");
    b.restart().await?;
    let deadline = Instant::now() + SETTLE.max(Duration::from_secs(n as u64 / 50));
    let (mut last, mut moved) = (0, Instant::now());
    loop {
        let got = burst_texts(&b, &chat).await.len();
        if got != last {
            (last, moved) = (got, Instant::now());
        }
        if got >= n || Instant::now() >= deadline || moved.elapsed() >= STILL {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    log.step("what b holds");
    let held = burst_texts(&b, &chat).await;
    let distinct = held.iter().collect::<HashSet<_>>().len();
    let stored = events_raw::items_tagged_since(b.store(), KIND_GROUP_EVENT, &gid, 0)
        .await
        .map(|v| v.len())
        .unwrap_or(0);
    let delivered = b.proxy().counters().events_to_client - events_before;
    let (live, other) = (
        seen.live.load(Ordering::Relaxed),
        seen.other.load(Ordering::Relaxed),
    );
    log.note("rows", held.len());
    log.note("rows_distinct", distinct);
    log.note("events_stored", stored);
    log.note("events_delivered", delivered);
    log.note("by_live", live);
    log.note("by_catch_up", other);
    log.note("neg_open", seen.neg_open.load(Ordering::Relaxed));
    log.note("neg_err", seen.neg_err.load(Ordering::Relaxed));
    ensure(
        seen.neg_open.load(Ordering::Relaxed) > 0 && seen.neg_err.load(Ordering::Relaxed) == 0,
        "b's catch-up did not reconcile by Negentropy: the path under test was not taken",
    )?;
    ensure(
        held.len() == n && distinct == n,
        format!(
            "b holds {} of {n} texts of the burst ({distinct} distinct) after its catch-up: \
             its proxy delivered {delivered} EVENTs ({live} by the live subscription, {other} \
             by the catch-up), b stored {stored} events of the group — the rest was lost \
             between the socket and the ingress",
            held.len(),
        ),
    )
}

/// a sends `n` texts to the group with its proxy keeping every event of
/// the group from the relay; the probe takes the signed events from a's
/// outbox and stores them on the relay itself, past the relay's limit of
/// 60 events a minute a connection. a is closed afterwards.
async fn write_burst(
    stand: &Stand,
    a: &mut Device,
    gid: &str,
    chat: &str,
    n: usize,
) -> Result<(), String> {
    a.proxy().drop_frames(
        Direction::ToRelay,
        Box::new(|t| t.starts_with("[\"EVENT\"") && t.contains("\"kind\":9,")),
    );
    for i in 0..n {
        a.rt()
            .group_send_text(gid, &format!("{PREFIX}{i}"), None)
            .await
            .map_err(|e| format!("a: send {i}: {e}"))?;
    }
    let rows = messages::ok_rows_since(a.store(), chat, 0)
        .await
        .map_err(|e| format!("a: messages: {e}"))?;
    let mut published = 0;
    for row in rows
        .iter()
        .filter(|r| r.text.as_deref().is_some_and(|t| t.starts_with(PREFIX)))
    {
        let local = row
            .outbox_local_id
            .as_deref()
            .ok_or("a: a text without its outbox row")?;
        let out = outbox::get(a.store(), local)
            .await
            .map_err(|e| format!("a: outbox: {e}"))?
            .ok_or("a: an outbox row is gone")?;
        let v: serde_json::Value =
            serde_json::from_str(&out.outbound_json).map_err(|e| format!("a: outbox json: {e}"))?;
        let event = signed_event_in(&v).ok_or("a: no signed event in an outbox row")?;
        let event = Event::from_json(event.to_string()).map_err(|e| format!("a: event: {e}"))?;
        stand.relay().publish(event).await?;
        published += 1;
    }
    a.stop().await;
    ensure(
        published == n,
        format!("a's outbox held {published} of {n} texts"),
    )
}

/// The first signed nostr event inside `v`, however the outbox wraps it.
fn signed_event_in(v: &serde_json::Value) -> Option<&serde_json::Value> {
    match v {
        serde_json::Value::Object(m) if m.contains_key("sig") && m.contains_key("kind") => Some(v),
        serde_json::Value::Object(m) => m.values().find_map(signed_event_in),
        serde_json::Value::Array(a) => a.iter().find_map(signed_event_in),
        _ => None,
    }
}

/// The texts of the burst in the group's chat, oldest first.
async fn burst_texts(b: &Device, chat: &str) -> Vec<String> {
    texts(b, chat)
        .await
        .into_iter()
        .filter(|t| t.starts_with(PREFIX))
        .collect()
}

async fn texts(d: &Device, chat: &str) -> Vec<String> {
    messages::ok_rows_since(d.store(), chat, 0)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m.text)
        .collect()
}

/// Counts what b's proxy carries with rules that drop nothing: the
/// Negentropy b opens, and the group's events it is sent by the live
/// subscription (`groups`) or another (the catch-up's).
fn count_frames(b: &Device) -> Arc<Seen> {
    let seen = Arc::new(Seen::default());
    let s = seen.clone();
    b.proxy().drop_frames(
        Direction::ToRelay,
        Box::new(move |t| {
            if t.starts_with("[\"NEG-OPEN\"") {
                s.neg_open.fetch_add(1, Ordering::Relaxed);
            }
            false
        }),
    );
    let s = seen.clone();
    b.proxy().drop_frames(
        Direction::ToClient,
        Box::new(move |t| {
            if t.starts_with("[\"NEG-ERR\"") {
                s.neg_err.fetch_add(1, Ordering::Relaxed);
            } else if t.starts_with("[\"EVENT\"") && t.contains("\"kind\":9,") {
                let live = t.starts_with("[\"EVENT\",\"groups\"");
                let n = if live { &s.live } else { &s.other };
                n.fetch_add(1, Ordering::Relaxed);
            }
            false
        }),
    );
    seen
}

fn group_filter(gid: &str) -> Filter {
    Filter::new()
        .kind(Kind::from(KIND_GROUP_EVENT))
        .custom_tag(SingleLetterTag::LOWERCASE_H, gid)
}

async fn view(d: &Device, gid: &str) -> Option<GroupView> {
    d.rt().group_get(gid).await.ok()
}

/// The link of a group as `relay`'s device would get it from its own home
/// set: a device of the stand knows its proxy alone, and a link whose `r=`
/// names another proxy is `server_unknown` there. Same relay behind both.
fn link_for(link: &str, relay: &str) -> String {
    let Some((head, query)) = link.split_once('?') else {
        return link.to_string();
    };
    let params: Vec<String> = query
        .split('&')
        .map(|p| match p.strip_prefix("r=") {
            Some(_) => format!("r={}", encode(relay)),
            None => p.to_string(),
        })
        .collect();
    format!("{head}?{}", params.join("&"))
}

/// Percent-encoding as `messenger_links::uri::encode` writes a link.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
