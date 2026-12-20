// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The linking of devices on the relays of the project
//! (internal/cloud-recovery.md §6, internal/messenger-wire.md §3): what the
//! module `cloud` asks of the messenger through its seams, on pools of
//! their own that live for one step of the procedure.
//!
//! Why pools of their own: a new device has no identity and, before the
//! servers are chosen, no relay in the pool of the runtime; the key T is
//! not the session's, and what comes to it must not reach the ingress.
//! The relays are those of the project's manifest for the region, the
//! ones the notes go through; with the user's own servers the procedure
//! does not go to the project at all.

use std::collections::HashSet;
use std::time::Duration;

use messenger_core::envelope::{Envelope, KIND_LINK_CODE, KIND_OWN_RUMOR, KIND_PEER_NOTE_RUMOR};
use messenger_core::outbound::{Filter, WireEvent};
use messenger_core::traits::{Clock, SystemClock};
use messenger_core::{EventId, MessengerError, Outbound, PubKey, Result, Scope, SubId, Transport};
use messenger_dm::keynotes::{self, KeptWrap, KeyNote};
use messenger_transport::{RelayConfig, RelayLink, RelayPool};
use nostr::prelude::{Event, EventBuilder, FinalizeEvent as _, Keys, Kind, Tag, Timestamp};
use tokio::sync::mpsc;
use veydan_pq::{AccountSecret, KemPublicKey};

use crate::relays::ServersMode;
use crate::MessengerRuntime;

/// How long a pool of a step waits for its first relay.
pub const CONNECT_PATIENCE: Duration = Duration::from_secs(8);
/// How long a lookup waits for the relays to answer.
pub const FETCH_PATIENCE: Duration = Duration::from_secs(6);
/// How far back a device waiting for a note of my own devices asks: the
/// note carries the real time; this covers clocks that disagree.
pub const OWN_NOTE_SKEW_SECS: i64 = 900;
/// The words of the error when the user keeps to their own servers.
pub const OWN_SERVERS: &str = "own_servers";
const LISTEN_QUEUE: usize = 16;
const SUB_KEY: &str = "key-listen";

/// The version of the content of a code event that this build writes.
pub const LINK_CONTENT_VERSION: u32 = 1;
/// The longest content of a code event that is read at all.
pub const LINK_CONTENT_MAX: usize = 8192;
/// The proof of a code event that names a key: HMAC-SHA256, whole,
/// written as 64 hex in lower case.
pub const LINK_MAC_LEN: usize = 32;

fn now() -> i64 {
    SystemClock.now().secs()
}

/// What the device that shows a code waits for (decision D16 of
/// internal/pq-plan.md, internal/cloud-recovery.md §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPurpose {
    /// A device without an account: the account, with its post-quantum
    /// secret when the sender holds one.
    Account,
    /// A device that has the account already: the post-quantum secret
    /// alone («подтвердить это устройство»).
    Confirm,
}

impl LinkPurpose {
    pub const fn as_str(self) -> &'static str {
        match self {
            LinkPurpose::Account => "account",
            LinkPurpose::Confirm => "confirm",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "account" => Some(LinkPurpose::Account),
            "confirm" => Some(LinkPurpose::Confirm),
            _ => None,
        }
    }
}

/// What the code event of a link says of the device that waits: its
/// `content` (internal/cloud-recovery.md §6, «Событие кода»).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOffer {
    /// An empty content: an app from before the one-time key. It reads a
    /// blob v1 in a NIP-44 wrap and nothing else.
    Old,
    /// The one-time ML-KEM-768 key the device made beside T, what it
    /// waits for, and the proof that binds both to T under the code
    /// (`mac`, [`LINK_MAC_LEN`] bytes: HMAC-SHA256 under a key only the
    /// eight words give, `veydan_recovery::devicelink::offer_mac`). The
    /// event is signed by T, but T is named to the sender by 44 bits a
    /// person compares by eye: the proof is what makes the key the
    /// device's, and the sender checks it before anything is sealed to
    /// the key. This crate carries the proof and does not know the code.
    Key { kem: Box<KemPublicKey>, purpose: LinkPurpose, mac: [u8; LINK_MAC_LEN] },
    /// A content this build does not read (a version or an algorithm it
    /// does not know, a damaged key): nothing is sent to that device.
    Unreadable,
}

#[derive(serde::Serialize)]
struct WrittenOffer<'a> {
    v: u32,
    kem: WrittenKem<'a>,
    #[serde(rename = "for")]
    purpose: &'a str,
    mac: &'a str,
}

#[derive(serde::Serialize)]
struct WrittenKem<'a> {
    alg: &'a str,
    key: &'a str,
}

#[derive(serde::Deserialize)]
struct ReadOffer {
    v: u64,
    kem: ReadKem,
    #[serde(rename = "for")]
    purpose: String,
    mac: String,
}

/// The proof of a content as it is written: 64 hex, lower case.
fn mac_of(text: &str) -> Option<[u8; LINK_MAC_LEN]> {
    let lower = text.len() == 2 * LINK_MAC_LEN && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !lower {
        return None;
    }
    hex::decode(text).ok()?.try_into().ok()
}

#[derive(serde::Deserialize)]
struct ReadKem {
    alg: String,
    key: String,
}

impl LinkOffer {
    /// The content of the code event of a device that waits for `purpose`
    /// with the one-time key `kem`, bound to T under the code by `mac`:
    /// `{"v":1,"kem":{"alg":"ml-kem-768","key":"<base64>"},"for":"account","mac":"<64 hex>"}`,
    /// the `kem` of a key record (kind 10390) under the same rules.
    pub fn content(kem: &KemPublicKey, purpose: LinkPurpose, mac: &[u8; LINK_MAC_LEN]) -> String {
        let key = kem.to_base64();
        let mac = hex::encode(mac);
        let written = WrittenOffer {
            v: LINK_CONTENT_VERSION,
            kem: WrittenKem { alg: veydan_pq::kem::ALG, key: &key },
            purpose: purpose.as_str(),
            mac: &mac,
        };
        serde_json::to_string(&written).expect("numbers and strings always serialize")
    }

    /// What a content says, strictly: empty is an old app; anything else
    /// is version 1 with the one algorithm, a key that reads, a known
    /// purpose and a proof of the right form, or it is not read: a content
    /// that names a key without a proof is no version 1 (whether the
    /// proof is the right one is the sender's to check, with the code). A
    /// field this build does not know is passed over (a later version
    /// adds, version 1 stays what it is); a field written twice is no
    /// content.
    pub fn parse(content: &str) -> Self {
        if content.is_empty() {
            return LinkOffer::Old;
        }
        if content.len() > LINK_CONTENT_MAX {
            return LinkOffer::Unreadable;
        }
        let Ok(read) = serde_json::from_str::<ReadOffer>(content) else { return LinkOffer::Unreadable };
        if read.v != u64::from(LINK_CONTENT_VERSION) || read.kem.alg != veydan_pq::kem::ALG {
            return LinkOffer::Unreadable;
        }
        match (KemPublicKey::from_base64(&read.kem.key), LinkPurpose::parse(&read.purpose), mac_of(&read.mac)) {
            (Ok(kem), Some(purpose), Some(mac)) => LinkOffer::Key { kem: Box::new(kem), purpose, mac },
            _ => LinkOffer::Unreadable,
        }
    }
}

/// The one-time ML-KEM-768 key of a link from its 32 bytes of seed: the
/// key of an account secret that is nobody's account (`AccountSecret::kem`),
/// so that the derivation is the one every key of the app goes through.
/// The seed lives in memory as long as the code does.
pub fn one_time_kem(seed: &[u8; 32]) -> veydan_pq::KemSecret {
    AccountSecret::from_bytes(*seed).kem()
}

/// The public half of [`one_time_kem`], base64, as the code event shows it.
pub fn one_time_kem_public(seed: &[u8; 32]) -> String {
    one_time_kem(seed).public_key().to_base64()
}

/// A note that came to a key, and whether its wrap was the hybrid one.
#[derive(Debug, Clone)]
pub struct Heard {
    pub note: KeyNote,
    /// The outer layer was sealed to the post-quantum key beside the key
    /// listened for (the one-time key of a link, or the account's).
    pub hybrid: bool,
}

/// The open event of a link code with a content: kind 30078 signed by T,
/// `d` the hex sha256 of the canonical code, forgotten at `expiration`.
/// (`messenger_dm::keynotes::link_code_event` writes the empty one.)
fn link_code_event_with(t: &Keys, d: &str, content: &str, created_at: i64, expiration: i64) -> Result<WireEvent> {
    let lower = d.len() == 64 && d.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !lower {
        return Err(MessengerError::Invalid("the d of a link code is 64 hex in lower case".into()));
    }
    let at = |secs: i64| Timestamp::from_secs(secs.max(0) as u64);
    let event = EventBuilder::new(Kind::from(KIND_LINK_CODE), content)
        .tags([Tag::identifier(d), Tag::expiration(at(expiration))])
        .custom_created_at(at(created_at))
        .finalize(t)
        .map_err(|e| MessengerError::Crypto(e.to_string()))?;
    Ok(WireEvent {
        id: EventId::parse(&event.id.to_hex()).ok_or_else(|| MessengerError::Crypto("bad event id".into()))?,
        json: serde_json::to_value(&event)?,
    })
}

/// A pool of `relays` with at least one connected, signing NIP-42 with
/// `signer`; or the transport error the screens show as "no connection to
/// the relays".
pub async fn open_pool(relays: &[RelayConfig], signer: Option<Keys>) -> Result<RelayPool> {
    if relays.is_empty() {
        return Err(MessengerError::Transport(
            "no relay of the project is known".into(),
        ));
    }
    let pool = RelayPool::new(signer);
    if let Err(e) = pool.set_relays(relays.to_vec()).await {
        pool.shutdown().await;
        return Err(e);
    }
    let deadline = tokio::time::Instant::now() + CONNECT_PATIENCE;
    while pool.connected().await == 0 {
        if tokio::time::Instant::now() >= deadline {
            pool.shutdown().await;
            return Err(MessengerError::Transport("no relay connected".into()));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(pool)
}

/// [`open_pool`] that waits for every relay of `relays` to connect, up to
/// [`CONNECT_PATIENCE`]: for a question whose empty answer counts only
/// when all of them gave it. The pool with those that connected by then;
/// the transport error when none did.
pub async fn open_pool_all(relays: &[RelayConfig], signer: Option<Keys>) -> Result<RelayPool> {
    let pool = open_pool(relays, signer).await?;
    let deadline = tokio::time::Instant::now() + CONNECT_PATIENCE;
    while pool.connected().await < relays.len() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(pool)
}

/// How many rounds [`publish_everywhere`] sends an event to the relays
/// that did not take it.
const EVERYWHERE_ROUNDS: u32 = 3;

/// `event` to every relay of `relays` (R3 of task 5б): the pool waits for
/// each to connect or to fail a try (up to [`CONNECT_PATIENCE`]), and the event goes again
/// to whoever did not take it, and to them alone, up to
/// [`EVERYWHERE_ROUNDS`] rounds; once every relay connected took it, the
/// rounds stop — one not there gets none (finding 11 of the re-review).
/// Done when one relay took it; those that did not are named in the log. A
/// relay that hides the event then hides it alone.
pub async fn publish_everywhere(relays: &[RelayConfig], signer: Option<Keys>, event: WireEvent) -> Result<()> {
    let pool = open_pool(relays, signer).await?;
    settle(&pool, CONNECT_PATIENCE).await;
    let url_of = |r: &RelayConfig| r.url.as_str().trim_end_matches('/').to_string();
    let mut took = std::collections::HashSet::new();
    let mut refused = Vec::new();
    for round in 1..=EVERYWHERE_ROUNDS {
        let mut sent = 0usize;
        // Every answer is waited for: the rounds below go by which relay
        // took it, and the pool is shut right after the last.
        match pool.publish_all(&messenger_core::Scope::Own, &event).await {
            Ok(ack) => {
                sent = ack.accepted_by.len() + ack.rejected_by.len();
                took.extend(ack.accepted_by.iter().map(|url| url.as_str().trim_end_matches('/').to_string()));
                refused = ack.rejected_by;
            }
            Err(e) if round == EVERYWHERE_ROUNDS && took.is_empty() => {
                pool.shutdown().await;
                return Err(e);
            }
            Err(_) => {}
        }
        let missing: Vec<RelayConfig> = relays.iter().filter(|r| !took.contains(&url_of(r))).cloned().collect();
        // Every relay took it, or every one connected did: the rest are
        // not there.
        if missing.is_empty() || (sent > 0 && refused.is_empty()) {
            break;
        }
        if round < EVERYWHERE_ROUNDS {
            tokio::time::sleep(Duration::from_millis(300 * u64::from(round))).await;
            // The next round goes to those that did not take it alone.
            if pool.set_relays(missing).await.is_err() {
                break;
            }
        }
    }
    pool.shutdown().await;
    if took.is_empty() {
        return Err(MessengerError::Transport(format!("no relay took the event: {refused:?}")));
    }
    if took.len() < relays.len() {
        let missing: Vec<&str> = relays
            .iter()
            .map(|r| r.url.as_str().trim_end_matches('/'))
            .filter(|url| !took.contains(*url))
            .collect();
        eprintln!("messenger: the key event of an answer did not reach {missing:?}");
    }
    Ok(())
}

/// Why a wait for the relays of a pool ended.
#[derive(Debug, PartialEq, Eq)]
enum Settled {
    /// Every relay is connected, or a try of it ended without a connection.
    Tried,
    /// The patience ran out first.
    Patience,
}

/// Waits for every relay of `pool` to connect, up to `patience`; a relay
/// whose try ended without a connection is not waited for any longer (N12
/// of the second re-review: a relay that is down cost the whole patience).
async fn settle(pool: &RelayPool, patience: Duration) -> Settled {
    let deadline = tokio::time::Instant::now() + patience;
    let mut down = std::collections::HashSet::new();
    loop {
        let links = pool.links().await;
        for (address, link) in &links {
            if *link == RelayLink::Down {
                down.insert(address.clone());
            }
        }
        if links.iter().all(|(address, link)| *link == RelayLink::Connected || down.contains(address)) {
            return Settled::Tried;
        }
        if tokio::time::Instant::now() >= deadline {
            return Settled::Patience;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `event` to `relays`: done when one relay took it.
pub async fn publish(relays: &[RelayConfig], signer: Option<Keys>, event: WireEvent) -> Result<()> {
    let pool = open_pool(relays, signer).await?;
    let ack = pool.send(Outbound::PublishOwn { event }).await;
    pool.shutdown().await;
    let ack = ack?;
    if ack.is_delivered() {
        Ok(())
    } else {
        Err(MessengerError::Transport(format!(
            "no relay took the event: {:?}",
            ack.rejected_by
        )))
    }
}

/// The gift wraps to the key of `keys` on `relays` (from `since` when
/// given), opened with it, each one once; what `accept` takes is handed
/// on. The pool closes when the receiver is dropped, and the keys go with
/// it. `kem`: the post-quantum key held beside `keys`, with which a
/// hybrid wrap opens (the key of the account when `keys` is the identity;
/// the one-time key of a link when `keys` is its T; `None`: only NIP-44
/// wraps open). Each note says which form its wrap had.
pub async fn listen<F>(
    relays: &[RelayConfig],
    keys: Keys,
    kem: Option<std::sync::Arc<messenger_giftwrap::Held>>,
    since: Option<i64>,
    accept: F,
) -> Result<mpsc::Receiver<Heard>>
where
    F: Fn(&KeyNote) -> bool + Send + 'static,
{
    let pool = open_pool(relays, Some(keys.clone())).await?;
    let mut events = pool.events();
    let mut filter = serde_json::json!({ "kinds": [1059], "#p": [keys.public_key().to_hex()] });
    if let Some(since) = since {
        filter["since"] = since.max(0).into();
    }
    if let Err(e) = pool
        .send(Outbound::Subscribe {
            id: SubId(SUB_KEY.into()),
            filter: Filter(filter),
            scope: Scope::Own,
        })
        .await
    {
        pool.shutdown().await;
        return Err(e);
    }
    let (tx, rx) = mpsc::channel(LISTEN_QUEUE);
    tokio::spawn(async move {
        let mut seen = HashSet::new();
        loop {
            let raw = tokio::select! {
                _ = tx.closed() => break,
                raw = events.recv() => raw,
            };
            let Some(raw) = raw else { break };
            if raw.kind != 1059 || !seen.insert(raw.id.as_hex().to_string()) {
                continue;
            }
            let Ok(event) = serde_json::from_value::<Event>(raw.json) else {
                continue;
            };
            let hybrid = messenger_giftwrap::is_hybrid(&event.content);
            let Some(note) = keynotes::open_wrap_with(&keys, messenger_giftwrap::Kems::of(kem.as_deref()), &event) else {
                continue;
            };
            if accept(&note) && tx.send(Heard { note, hybrid }).await.is_err() {
                break;
            }
        }
        pool.shutdown().await;
    });
    Ok(rx)
}

/// A live code of a link on the relays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundCode {
    /// The key T that signed it.
    pub pubkey: PubKey,
    /// Its NIP-40 `expiration`, unix seconds, when it names one.
    pub expiration: Option<u64>,
    /// What its content says of the device that waits.
    pub offer: LinkOffer,
}

/// [`MessengerRuntime::find_answer_key`] on `relays`.
pub async fn find_answer_key(relays: &[RelayConfig], t: &PubKey) -> Result<AnswerOffer> {
    let pool = open_pool(relays, None).await?;
    let filter = Filter(serde_json::json!({ "kinds": [KIND_LINK_CODE], "authors": [t.as_hex()], "#d": [t.as_hex()] }));
    let found = pool.fetch_answered(&filter, &messenger_core::Scope::Own, FETCH_PATIENCE).await;
    pool.shutdown().await;
    Ok(pick_answer_key(found?.0, t, now()))
}

/// The key that published the latest live kind 30078 under `d` on
/// `relays`, with its `expiration` and what its content offers; several
/// under one `d`: the latest by `created_at` (the proof in its content
/// catches a swap: the sender, who knows the code, refuses an event whose
/// proof is not of the code, T and the key it names; and a T without the
/// code opens nothing). `t`: the key T the asker already knows (a scanned
/// QR), and then only its event is taken. Each event's signature is
/// checked, by the pool and again where the event is chosen
/// ([`pick_link_code`]), so the content is its author's.
pub async fn find_link_code(relays: &[RelayConfig], d: &str, t: Option<&PubKey>) -> Result<Option<FoundCode>> {
    let pool = open_pool(relays, None).await?;
    let mut filter = serde_json::json!({ "kinds": [KIND_LINK_CODE], "#d": [d] });
    if let Some(t) = t {
        filter["authors"] = serde_json::json!([t.as_hex()]);
    }
    let filter = Filter(filter);
    let found = pool.fetch(&filter, &messenger_core::Scope::Own, FETCH_PATIENCE).await;
    pool.shutdown().await;
    Ok(pick_link_code(found?, d, t, now()))
}

/// The event of a code among what the relays gave: of the kind, under
/// `d`, not expired at `at`, the latest. Its id and its signature are
/// checked here, whatever checked them on the way: the one-time
/// post-quantum key in its content is its author's by that signature
/// (the fingerprint the two screens compare covers T, not the key), so a
/// key is never read from an event its author did not sign. With `t` (a
/// scanned link names it) the author must be that very key; without it
/// the author is the T the answer names. That the author is the device
/// that shows the code, and not somebody whose T has the same four words
/// of fingerprint, is told by the proof the content carries
/// ([`LinkOffer::Key`]), which is the sender's to check.
fn pick_link_code(found: Vec<serde_json::Value>, d: &str, t: Option<&PubKey>, at: i64) -> Option<FoundCode> {
    found
        .into_iter()
        .filter_map(|json| serde_json::from_value::<Event>(json).ok())
        .filter(|e| e.verify().is_ok())
        .filter(|e| e.kind.as_u16() == KIND_LINK_CODE && e.tags.identifier().as_deref() == Some(d))
        .filter(|e| t.is_none_or(|t| e.pubkey.to_hex() == t.as_hex()))
        .filter(|e| !e.is_expired_at(Timestamp::from_secs(at.max(0) as u64)))
        .max_by_key(|e| e.created_at)
        .and_then(|e| {
            Some(FoundCode {
                pubkey: PubKey::parse(&e.pubkey.to_hex())?,
                expiration: e.tags.expiration().map(|t| t.as_secs()),
                offer: LinkOffer::parse(&e.content),
            })
        })
}

/// The word of the purpose of the key event of an answer.
pub const ANSWER_PURPOSE: &str = "recovery.answer";

/// What the key event of an answer to a recovery request says
/// (internal/cloud-recovery.md 8.7, decision D16 of internal/pq-plan.md):
/// kind 30078 signed by T, `d` the hex of T, its content
/// `{"v":1,"kem":{"alg":"ml-kem-768","key":"<base64>"},"for":"recovery.answer"}`.
/// No proof beside the key: T's signature binds the key to T, and T is
/// bound to the request by vcloud and by the code said by voice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerOffer {
    /// No event of T under its own `d` on the relays that answered: an app
    /// from before the key, which reads a NIP-44 wrap alone.
    Old,
    /// Events of T under its own `d`, each expired: never «an old app» —
    /// nothing is sent (R3).
    Expired,
    /// The one-time ML-KEM-768 key the answer is sealed to with T.
    Key(Box<KemPublicKey>),
    /// An event of T this build does not read: nothing is sent to it.
    Unreadable,
}

#[derive(serde::Serialize)]
struct WrittenAnswerOffer<'a> {
    v: u32,
    kem: WrittenKem<'a>,
    #[serde(rename = "for")]
    purpose: &'a str,
}

#[derive(serde::Deserialize)]
struct ReadAnswerOffer {
    v: u64,
    kem: ReadKem,
    #[serde(rename = "for")]
    purpose: String,
}

impl AnswerOffer {
    /// The content of the key event of an answer for the one-time key `kem`.
    pub fn content(kem: &KemPublicKey) -> String {
        let key = kem.to_base64();
        let written = WrittenAnswerOffer {
            v: LINK_CONTENT_VERSION,
            kem: WrittenKem { alg: veydan_pq::kem::ALG, key: &key },
            purpose: ANSWER_PURPOSE,
        };
        serde_json::to_string(&written).expect("numbers and strings always serialize")
    }

    /// What a content says, strictly, as [`LinkOffer::parse`]: version 1,
    /// the one algorithm, a key that reads and the one purpose, or it is
    /// not read. A field this build does not know is passed over; a field
    /// written twice is no content.
    pub fn parse(content: &str) -> Self {
        if content.len() > LINK_CONTENT_MAX {
            return AnswerOffer::Unreadable;
        }
        let Ok(read) = serde_json::from_str::<ReadAnswerOffer>(content) else { return AnswerOffer::Unreadable };
        if read.v != u64::from(LINK_CONTENT_VERSION) || read.kem.alg != veydan_pq::kem::ALG || read.purpose != ANSWER_PURPOSE {
            return AnswerOffer::Unreadable;
        }
        match KemPublicKey::from_base64(&read.kem.key) {
            Ok(kem) => AnswerOffer::Key(Box::new(kem)),
            Err(_) => AnswerOffer::Unreadable,
        }
    }
}

/// The key event of an answer among what the relays answered: of the
/// kind, signed by `t` (checked here whatever checked it on the way), under
/// `d` = the hex of `t`, not expired at `at`, the latest. None:
/// [`AnswerOffer::Old`]; only expired ones: [`AnswerOffer::Expired`].
fn pick_answer_key(found: Vec<serde_json::Value>, t: &PubKey, at: i64) -> AnswerOffer {
    let of_t: Vec<Event> = found
        .into_iter()
        .filter_map(|json| serde_json::from_value::<Event>(json).ok())
        .filter(|e| e.verify().is_ok())
        .filter(|e| e.kind.as_u16() == KIND_LINK_CODE && e.pubkey.to_hex() == t.as_hex())
        .filter(|e| e.tags.identifier().as_deref() == Some(t.as_hex()))
        .collect();
    if of_t.is_empty() {
        return AnswerOffer::Old;
    }
    of_t.into_iter()
        .filter(|e| !e.is_expired_at(Timestamp::from_secs(at.max(0) as u64)))
        .max_by_key(|e| e.created_at)
        .map_or(AnswerOffer::Expired, |e| AnswerOffer::parse(&e.content))
}

/// The picture of a link as a QR code: the generator of group links, so
/// that every code of the app looks the same.
pub fn link_qr_svg(link: &str) -> Result<String> {
    messenger_groups::qr::link_svg(link)
}

impl MessengerRuntime {
    /// The relays of the project's manifest for the region: where the
    /// notes of a link go. Refused in silent mode, and with the user's own
    /// servers (the procedure is the project's).
    pub async fn project_relays(&self) -> Result<Vec<RelayConfig>> {
        if self.relays().is_silent().await? {
            return Err(MessengerError::Transport("silent mode".into()));
        }
        if self.relays().servers_mode().await? == Some(ServersMode::Own) {
            return Err(MessengerError::Invalid(OWN_SERVERS.into()));
        }
        let (manifest, _) = self.relays().current_manifest().await?;
        let region = self.relays().region().await?;
        Ok(manifest
            .relays_for_region(&region)
            .into_iter()
            .filter_map(|r| {
                Some(RelayConfig {
                    url: messenger_core::RelayUrl::parse(&r.url)?,
                    read: r.read,
                    write: r.write,
                    api_key: r.auth.as_ref().and_then(|a| a.secret().map(String::from)),
                    server_id: None,
                })
            })
            .collect())
    }

    /// The notes from other keys (rumor kind 30079) that come to the key
    /// `t`, before or without an identity. Dropping the receiver ends it.
    /// `kem_seed`: the seed of the one-time key shown beside `t`
    /// ([`one_time_kem`]); a hybrid wrap opens with that key and with no
    /// other, so a note sealed to another post-quantum key is not heard.
    pub async fn listen_as_key(&self, t: Keys, kem_seed: Option<&[u8; 32]>) -> Result<mpsc::Receiver<Heard>> {
        let kem = kem_seed.map(|seed| std::sync::Arc::new(messenger_giftwrap::Held::new(one_time_kem(seed), 0)));
        let relays = self.project_relays().await?;
        listen(&relays, t, kem, None, |note| {
            note.rumor_kind == KIND_PEER_NOTE_RUMOR
        })
        .await
    }

    /// A note to the key `to`, sealed by the identity, forgotten at
    /// `expiration`; the wrap and its outer key, for the deletion later.
    pub async fn send_note_to_key(
        &self,
        to: &PubKey,
        envelope: &Envelope,
        expiration: i64,
    ) -> Result<KeptWrap> {
        let relays = self.project_relays().await?;
        let keys = self.identity().load_keys().await?;
        let kept = keynotes::wrap_note_to_key(&keys, to, &envelope.encode(), now(), expiration)?;
        publish(&relays, Some(keys), kept.wrap.clone()).await?;
        Ok(kept)
    }

    /// [`Self::send_note_to_key`] under the hybrid seal: to `to` and to
    /// `kem`, the one-time ML-KEM-768 key (base64) its holder showed in
    /// the code event of a link. A key that does not read is `Invalid`,
    /// and nothing is sent: there is no way down to NIP-44 from here.
    pub async fn send_note_to_key_sealed(
        &self,
        to: &PubKey,
        kem: &str,
        envelope: &Envelope,
        expiration: i64,
    ) -> Result<KeptWrap> {
        let kem = KemPublicKey::from_base64(kem)
            .map_err(|e| MessengerError::Invalid(format!("the one-time key of the link: {e}")))?;
        let relays = self.project_relays().await?;
        let keys = self.identity().load_keys().await?;
        let kept = keynotes::wrap_note_to_key_sealed(&keys, to, &kem, &envelope.encode(), now(), expiration)?;
        publish(&relays, Some(keys), kept.wrap.clone()).await?;
        Ok(kept)
    }

    /// A note to my own devices in a NIP-44 wrap whatever key of my
    /// account is known: for the one note whose reader may be an app from
    /// before the hybrid wrap, or a device of mine that does not hold the
    /// secret of the account (`device.link.done` after a blob that brought
    /// no secret; its content is the public key T).
    pub async fn send_own_note_classic(&self, envelope: &Envelope) -> Result<EventId> {
        let relays = self.project_relays().await?;
        let keys = self.identity().load_keys().await?;
        let wrap = keynotes::wrap_own_now(&keys, None, &envelope.encode(), now())?;
        let id = wrap.id.clone();
        publish(&relays, Some(keys), wrap).await?;
        Ok(id)
    }

    /// A note to my own devices, stamped with the real time.
    pub async fn send_own_note_now(&self, envelope: &Envelope) -> Result<EventId> {
        let relays = self.project_relays().await?;
        let keys = self.identity().load_keys().await?;
        let wrap = self.dm().wrap_own_now(&keys, &envelope.encode(), now()).await?;
        let id = wrap.id.clone();
        publish(&relays, Some(keys), wrap).await?;
        Ok(id)
    }

    /// Waits until `until` (unix seconds) for a note of my own devices of
    /// type `t` whose field `field` is `value`: whether it came.
    pub async fn await_own_note(
        &self,
        t: &str,
        field: &str,
        value: &str,
        until: i64,
    ) -> Result<bool> {
        let relays = self.project_relays().await?;
        let keys = self.identity().load_keys().await?;
        let (t, field, value) = (t.to_string(), field.to_string(), value.to_string());
        // A note of my own devices is sealed to the key of my account when
        // its sender knows one: it opens with the secret this device holds.
        let _ = self.pq.mine().await;
        let mut rx = listen(
            &relays,
            keys,
            self.pq.slot().get(),
            Some(now() - OWN_NOTE_SKEW_SECS),
            move |note| {
                note.rumor_kind == KIND_OWN_RUMOR
                    && note.envelope.t == t
                    && note.envelope.str_field(&field) == Some(value.as_str())
            },
        )
        .await?;
        let wait = Duration::from_secs(until.saturating_sub(now()).max(0) as u64);
        Ok(matches!(
            tokio::time::timeout(wait, rx.recv()).await,
            Ok(Some(_))
        ))
    }

    /// The open event of a link code, signed by `t`: kind 30078 with `d`,
    /// forgotten at `expiration`. Its id, for the deletion later. `offer`:
    /// the seed of the one-time key of the device, what it waits for and
    /// the proof of both under the code, written into the content
    /// ([`LinkOffer::content`]); `None` writes the empty content of an app
    /// from before the key.
    pub async fn publish_link_code(
        &self,
        t: &Keys,
        d: &str,
        expiration: i64,
        offer: Option<(&[u8; 32], LinkPurpose, &[u8; LINK_MAC_LEN])>,
    ) -> Result<EventId> {
        let relays = self.project_relays().await?;
        let event = match offer {
            Some((seed, purpose, mac)) => {
                let content = LinkOffer::content(one_time_kem(seed).public_key(), purpose, mac);
                link_code_event_with(t, d, &content, now(), expiration)?
            }
            None => keynotes::link_code_event(t, d, now(), expiration)?,
        };
        let id = event.id.clone();
        publish(&relays, Some(t.clone()), event).await?;
        Ok(id)
    }

    /// The key T behind a link code, its `expiration` and what it offers,
    /// if a live one is on the relays; with `t` (the key a QR named), the
    /// event of that key alone.
    pub async fn find_link_code(&self, d: &str, t: Option<&PubKey>) -> Result<Option<FoundCode>> {
        let relays = self.project_relays().await?;
        find_link_code(&relays, d, t).await
    }

    /// The key event of an answer (internal/cloud-recovery.md 8.7): kind
    /// 30078 signed by `t`, `d` the hex of `t`, made at `created_at` and
    /// forgotten at `expiration`, whose content names the one-time key of
    /// `seed` ([`one_time_kem`]) for `recovery.answer`. To every relay of
    /// the project ([`publish_everywhere`]); done when one took it.
    pub async fn publish_answer_key(
        &self,
        t: &Keys,
        seed: &[u8; 32],
        created_at: i64,
        expiration: i64,
    ) -> Result<EventId> {
        let relays = self.project_relays().await?;
        let content = AnswerOffer::content(one_time_kem(seed).public_key());
        let event = link_code_event_with(t, &t.public_key().to_hex(), &content, created_at, expiration)?;
        let id = event.id.clone();
        publish_everywhere(&relays, Some(t.clone()), event).await?;
        Ok(id)
    }

    /// What the relays of the project hold of the key event of an answer
    /// of the key `t`, after a real answer: only what a relay answered to
    /// its end counts, and none answering is a transport error, never
    /// [`AnswerOffer::Old`].
    pub async fn find_answer_key(&self, t: &PubKey) -> Result<AnswerOffer> {
        let relays = self.project_relays().await?;
        find_answer_key(&relays, t).await
    }

    /// NIP-09: `signer` asks the relays of the project to delete its events
    /// `ids` of `kind`.
    pub async fn delete_events(&self, signer: &Keys, ids: &[EventId], kind: u16) -> Result<()> {
        let relays = self.project_relays().await?;
        let event = keynotes::deletion(signer, ids, kind, now())?;
        publish(&relays, Some(signer.clone()), event).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use messenger_core::envelope::{T_DEVICE_LINK, T_DEVICE_LINK_DONE};
    use messenger_core::RelayUrl;
    use nostr_sdk::local_relay::LocalRelay;

    pub(crate) async fn local_relay() -> (LocalRelay, Vec<RelayConfig>) {
        let relay = messenger_testkit::local_relay().await;
        let url = relay.url().await;
        let url = RelayUrl::parse(url.as_str_without_trailing_slash()).expect("url");
        (
            relay,
            vec![RelayConfig {
                url,
                read: true,
                write: true,
                api_key: None,
                server_id: None,
            }],
        )
    }

    fn pk(k: &Keys) -> PubKey {
        PubKey::parse(&k.public_key().to_hex()).expect("key")
    }

    async fn wraps_to(relays: &[RelayConfig], to: &Keys) -> usize {
        let pool = open_pool(relays, None).await.expect("pool");
        let filter =
            Filter(serde_json::json!({ "kinds": [1059], "#p": [to.public_key().to_hex()] }));
        let n = pool
            .fetch(&filter, &messenger_core::Scope::Own, FETCH_PATIENCE)
            .await
            .expect("fetch")
            .len();
        pool.shutdown().await;
        n
    }

    /// The whole exchange of a link on a relay: the code published by T and
    /// found by the old device, the note to T heard by the new one alone,
    /// the note of my own devices heard by the old one, the deletions.
    #[tokio::test]
    async fn a_link_goes_over_the_relay_and_leaves_nothing_behind() {
        let (_relay, relays) = local_relay().await;
        let (old, t, stranger) = (Keys::generate(), Keys::generate(), Keys::generate());
        let start = now();

        // New device: the code on the relay, then it listens as T.
        let d = "5e".repeat(32);
        let code = keynotes::link_code_event(&t, &d, start, start + 600).expect("code");
        let code_id = code.id.clone();
        publish(&relays, Some(t.clone()), code)
            .await
            .expect("published");
        let mut heard = listen(&relays, t.clone(), None, None, |n| {
            n.rumor_kind == KIND_PEER_NOTE_RUMOR
        })
        .await
        .expect("listen");

        // Old device: the key behind the code and its end, and nothing
        // behind another.
        assert_eq!(
            find_link_code(&relays, &d, None).await.expect("lookup"),
            Some(FoundCode {
                pubkey: pk(&t),
                expiration: Some((start + 600) as u64),
                offer: LinkOffer::Old,
            })
        );
        assert_eq!(
            find_link_code(&relays, &"00".repeat(32), None)
                .await
                .expect("lookup"),
            None
        );

        // A stranger listening on its own key hears nothing of it.
        let mut strangers = listen(&relays, stranger.clone(), None, None, |_| true)
            .await
            .expect("listen");

        let note = Envelope::new(T_DEVICE_LINK).with("blob", "AQID");
        let kept = keynotes::wrap_note_to_key(&old, &pk(&t), &note.encode(), now(), now() + 600)
            .expect("wrap");
        publish(&relays, Some(old.clone()), kept.wrap.clone())
            .await
            .expect("sent");
        let got = tokio::time::timeout(Duration::from_secs(30), heard.recv())
            .await
            .expect("in time")
            .expect("a note");
        assert_eq!(got.note.from, pk(&old), "the sealer is the old device");
        assert_eq!(got.note.envelope.str_field("blob"), Some("AQID"));
        // A note to the stranger, sent after it on the same relay, is the
        // first thing the stranger hears: anything of the note to T would
        // have come before it.
        let marker = Envelope::new(T_DEVICE_LINK).with("blob", "marker");
        let to_stranger = keynotes::wrap_note_to_key(&old, &pk(&stranger), &marker.encode(), now(), now() + 600)
            .expect("wrap");
        publish(&relays, Some(old.clone()), to_stranger.wrap)
            .await
            .expect("sent");
        let first = tokio::time::timeout(Duration::from_secs(30), strangers.recv())
            .await
            .expect("in time")
            .expect("a note");
        assert_eq!(first.note.envelope.str_field("blob"), Some("marker"), "nothing of the note to T");

        // The new device, now with my key, tells my devices it is in.
        let done = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t.public_key().to_hex());
        let t_hex = t.public_key().to_hex();
        let mut waiting = listen(
            &relays,
            old.clone(),
            None,
            Some(now() - OWN_NOTE_SKEW_SECS),
            move |n| {
                n.rumor_kind == KIND_OWN_RUMOR
                    && n.envelope.t == T_DEVICE_LINK_DONE
                    && n.envelope.str_field("t_pub") == Some(t_hex.as_str())
            },
        )
        .await
        .expect("listen");
        let own = keynotes::wrap_own_now(&old, None, &done.encode(), now()).expect("own");
        publish(&relays, Some(old.clone()), own)
            .await
            .expect("sent");
        let came = tokio::time::timeout(Duration::from_secs(30), waiting.recv())
            .await
            .expect("in time")
            .expect("the note");
        assert_eq!(came.note.from, pk(&old));

        // The old device deletes its wrap, the new one its code.
        assert_eq!(wraps_to(&relays, &t).await, 1);
        let del = keynotes::deletion(
            &kept.wrapper,
            std::slice::from_ref(&kept.wrap.id),
            1059,
            now(),
        )
        .expect("deletion");
        publish(&relays, Some(kept.wrapper.clone()), del)
            .await
            .expect("deleted");
        assert_eq!(
            wraps_to(&relays, &t).await,
            0,
            "the wrap with the nsec is gone"
        );
        let del = keynotes::deletion(&t, &[code_id], KIND_LINK_CODE, now()).expect("deletion");
        publish(&relays, Some(t.clone()), del)
            .await
            .expect("deleted");
        assert_eq!(find_link_code(&relays, &d, None).await.expect("lookup"), None);
    }

    /// What the link flow of task 2д-2 builds on (decision D16 of
    /// internal/pq-plan.md): a note sealed to a one-time post-quantum key
    /// crosses the relay under the hybrid seal, is heard by whoever
    /// listens as T with that key, and whoever listens with the secret key
    /// of T alone hears nothing of it; the note to my own devices sealed to
    /// the key of the account likewise.
    #[tokio::test]
    async fn a_note_sealed_to_a_one_time_key_is_heard_with_that_key_alone() {
        let (_relay, relays) = local_relay().await;
        let (old, t) = (Keys::generate(), Keys::generate());
        let once = veydan_pq::AccountSecret::generate().unwrap();
        let key = once.kem().public_key().clone();
        let held = std::sync::Arc::new(messenger_giftwrap::Held::new(once.kem(), 0));
        let mut with = listen(&relays, t.clone(), Some(held.clone()), None, |n| n.rumor_kind == KIND_PEER_NOTE_RUMOR).await.expect("listen");
        let mut without = listen(&relays, t.clone(), None, None, |_| true).await.expect("listen");

        let note = Envelope::new(T_DEVICE_LINK).with("blob", "AQID");
        let sealed = keynotes::wrap_note_to_key_sealed(&old, &pk(&t), &key, &note.encode(), now(), now() + 600).expect("wrap");
        assert!(messenger_giftwrap::is_hybrid(sealed.wrap.json["content"].as_str().unwrap()));
        publish(&relays, Some(old.clone()), sealed.wrap.clone()).await.expect("sent");
        let got = tokio::time::timeout(Duration::from_secs(30), with.recv()).await.expect("in time").expect("a note");
        assert_eq!((got.note.from, got.note.envelope.str_field("blob")), (pk(&old), Some("AQID")));
        // A note under NIP-44 sent after it is the first thing the
        // listener without the key hears.
        let marker = Envelope::new(T_DEVICE_LINK).with("blob", "marker");
        let plain = keynotes::wrap_note_to_key(&old, &pk(&t), &marker.encode(), now(), now() + 600).expect("wrap");
        publish(&relays, Some(old.clone()), plain.wrap).await.expect("sent");
        let first = tokio::time::timeout(Duration::from_secs(30), without.recv()).await.expect("in time").expect("a note");
        assert_eq!(first.note.envelope.str_field("blob"), Some("marker"), "nothing of the sealed note");

        // To my own devices, sealed to a key: heard with it alone.
        let done = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t.public_key().to_hex());
        let mut mine = listen(&relays, old.clone(), Some(held), Some(now() - OWN_NOTE_SKEW_SECS), |n| n.rumor_kind == KIND_OWN_RUMOR).await.expect("listen");
        let mut blind = listen(&relays, old.clone(), None, Some(now() - OWN_NOTE_SKEW_SECS), |_| true).await.expect("listen");
        let own = keynotes::wrap_own_now(&old, Some(&key), &done.encode(), now()).expect("own");
        assert!(messenger_giftwrap::is_hybrid(own.json["content"].as_str().unwrap()));
        publish(&relays, Some(old.clone()), own).await.expect("sent");
        let came = tokio::time::timeout(Duration::from_secs(30), mine.recv()).await.expect("in time").expect("the note");
        assert_eq!(came.note.envelope.t, T_DEVICE_LINK_DONE);
        // A note under NIP-44 sent after it is the first one heard without the key.
        let marker = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", "marker");
        publish(&relays, Some(old.clone()), keynotes::wrap_own_now(&old, None, &marker.encode(), now()).expect("own")).await.expect("sent");
        let first = tokio::time::timeout(Duration::from_secs(30), blind.recv()).await.expect("in time").expect("a note");
        assert_eq!(first.note.envelope.str_field("t_pub"), Some("marker"), "nothing of the sealed note");
    }

    /// The content of a code event (internal/cloud-recovery.md §6,
    /// «Событие кода»): written as one line of JSON, read strictly, and an
    /// app from before it reads the event as it always did (it never looked
    /// at the content: `FoundCode` then was the key and the expiration).
    #[test]
    fn the_content_of_a_code_event_is_read_strictly() {
        let seed = [7u8; 32];
        let kem = one_time_kem(&seed).public_key().clone();
        let mac = [0xa5u8; LINK_MAC_LEN];
        let good = LinkOffer::content(&kem, LinkPurpose::Account, &mac);
        assert_eq!(
            good,
            format!(
                r#"{{"v":1,"kem":{{"alg":"ml-kem-768","key":"{}"}},"for":"account","mac":"{}"}}"#,
                kem.to_base64(),
                "a5".repeat(32)
            )
        );
        assert_eq!(one_time_kem_public(&seed), kem.to_base64());
        assert_ne!(one_time_kem_public(&[8u8; 32]), kem.to_base64(), "another seed, another key");
        assert_eq!(LinkOffer::parse(&good), LinkOffer::Key { kem: Box::new(kem.clone()), purpose: LinkPurpose::Account, mac });
        let confirm = LinkOffer::content(&kem, LinkPurpose::Confirm, &mac);
        assert_eq!(LinkOffer::parse(&confirm), LinkOffer::Key { kem: Box::new(kem.clone()), purpose: LinkPurpose::Confirm, mac });
        assert_eq!(LinkOffer::parse(""), LinkOffer::Old, "an app from before the key");
        // A field of a later version is passed over.
        let more = good.replacen("{", r#"{"later":[1,2],"#, 1);
        assert_eq!(LinkOffer::parse(&more), LinkOffer::Key { kem: Box::new(kem.clone()), purpose: LinkPurpose::Account, mac });
        for bad in [
            " ".to_string(),
            "{}".to_string(),
            "garbage".to_string(),
            good.replace("\"v\":1", "\"v\":2"),
            good.replace("\"v\":1", "\"v\":\"1\""),
            good.replace("ml-kem-768", "ml-kem-1024"),
            good.replace("\"for\":\"account\"", "\"for\":\"other\""),
            good.replace(",\"for\":\"account\"", ""),
            // A key without a proof, or with one of another form: the
            // content of a build that was never released, and no version 1.
            good.replace(&format!(",\"mac\":\"{}\"", "a5".repeat(32)), ""),
            good.replace(&"a5".repeat(32), &"A5".repeat(32)),
            good.replace(&"a5".repeat(32), &"a5".repeat(31)),
            good.replace(&"a5".repeat(32), &"a5".repeat(33)),
            good.replace(&"a5".repeat(32), &format!("{}zz", "a5".repeat(31))),
            good.replace(&format!("\"{}\"", "a5".repeat(32)), "null"),
            good.replacen("\"key\":\"", "\"key\":\"AAAA", 1),
            good.replacen("{", r#"{"v":1,"#, 1),
            format!("{good}{}", " ".repeat(LINK_CONTENT_MAX)),
        ] {
            assert_eq!(LinkOffer::parse(&bad), LinkOffer::Unreadable, "{}", &bad[..bad.len().min(60)]);
        }
        // The event itself: the tags an old reader looks at, and the content.
        let t = Keys::generate();
        let d = "9c".repeat(32);
        let event = link_code_event_with(&t, &d, &good, 100, 700).expect("event");
        let event: Event = serde_json::from_value(event.json).expect("an event");
        assert_eq!(event.kind.as_u16(), KIND_LINK_CODE);
        assert_eq!(event.tags.identifier().as_deref(), Some(d.as_str()));
        assert_eq!(event.tags.expiration().map(|t| t.as_secs()), Some(700));
        assert_eq!(event.content, good);
        assert!(event.verify().is_ok());
        assert!(link_code_event_with(&t, "short", &good, 100, 700).is_err());
    }

    /// The one-time key of a code is taken only from an event its author
    /// signed: an event with another content under the old signature, or
    /// with the name of T over somebody else's signature, is no event of
    /// a code, and after a scanned link only the event of that T counts.
    #[test]
    fn a_code_event_that_t_did_not_sign_gives_no_key() {
        let (t, other) = (Keys::generate(), Keys::generate());
        let d = "9c".repeat(32);
        let kem = one_time_kem(&[7u8; 32]).public_key().clone();
        let theirs = one_time_kem(&[8u8; 32]).public_key().clone();
        let mac = [0x3cu8; LINK_MAC_LEN];
        let content = LinkOffer::content(&kem, LinkPurpose::Account, &mac);
        let signed = link_code_event_with(&t, &d, &content, 100, 700).expect("event").json;
        let wanted = LinkOffer::Key { kem: Box::new(kem.clone()), purpose: LinkPurpose::Account, mac };
        for asked in [Some(pk(&t)), None] {
            let found = pick_link_code(vec![signed.clone()], &d, asked.as_ref(), 200).expect("found");
            assert_eq!((found.pubkey, found.expiration, found.offer), (pk(&t), Some(700), wanted.clone()));
        }
        // Another key in the content, the signature of T as it was.
        let mut swapped = signed.clone();
        swapped["content"] = serde_json::json!(LinkOffer::content(&theirs, LinkPurpose::Account, &mac));
        // Somebody else's event under the name of T.
        let by_other = link_code_event_with(&other, &d, &LinkOffer::content(&theirs, LinkPurpose::Account, &mac), 150, 700)
            .expect("event")
            .json;
        let mut renamed = by_other.clone();
        renamed["pubkey"] = serde_json::json!(t.public_key().to_hex());
        // A signature that is not of the event.
        let mut resigned = signed.clone();
        resigned["sig"] = by_other["sig"].clone();
        for forged in [swapped, renamed, resigned] {
            for asked in [Some(pk(&t)), None] {
                assert!(pick_link_code(vec![forged.clone()], &d, asked.as_ref(), 200).is_none());
            }
        }
        // A later event of another key under the same words: not the one
        // of a scanned T; by the words alone it is the one found, with the
        // proof it carries as it carries it — whether that proof is of the
        // code is checked by the sender, who knows the code (the module
        // `cloud`, `Linker::resolve`), and an event of somebody who does
        // not know the words fails there.
        let both = vec![signed.clone(), by_other.clone()];
        assert_eq!(pick_link_code(both.clone(), &d, Some(&pk(&t)), 200).expect("found").pubkey, pk(&t));
        assert_eq!(pick_link_code(both, &d, None, 200).expect("found").pubkey, pk(&other));
        // Past its expiration, or under other words: nothing.
        assert!(pick_link_code(vec![signed.clone()], &d, None, 701).is_none());
        assert!(pick_link_code(vec![signed], &"9d".repeat(32), None, 200).is_none());
    }

    /// The key event of an answer to a recovery request
    /// (internal/cloud-recovery.md 8.7): written as one line of JSON, read
    /// strictly, taken only from an event T signed under its own `d`, not
    /// expired; no event at all is an app from before the key.
    #[test]
    fn the_key_event_of_an_answer_is_read_strictly_and_from_t_alone() {
        let seed = [9u8; 32];
        let kem = one_time_kem(&seed).public_key().clone();
        let good = AnswerOffer::content(&kem);
        assert_eq!(
            good,
            format!(r#"{{"v":1,"kem":{{"alg":"ml-kem-768","key":"{}"}},"for":"recovery.answer"}}"#, kem.to_base64())
        );
        assert_eq!(AnswerOffer::parse(&good), AnswerOffer::Key(Box::new(kem.clone())));
        let more = good.replacen("{", r#"{"later":true,"#, 1);
        assert_eq!(AnswerOffer::parse(&more), AnswerOffer::Key(Box::new(kem.clone())));
        for bad in [
            String::new(),
            "{}".to_string(),
            good.replace("\"v\":1", "\"v\":2"),
            good.replace("ml-kem-768", "ml-kem-1024"),
            good.replace("recovery.answer", "account"),
            good.replace(",\"for\":\"recovery.answer\"", ""),
            good.replacen("\"key\":\"", "\"key\":\"AAAA", 1),
            good.replacen("{", r#"{"v":1,"#, 1),
            format!("{good}{}", " ".repeat(LINK_CONTENT_MAX)),
        ] {
            assert_eq!(AnswerOffer::parse(&bad), AnswerOffer::Unreadable, "{}", &bad[..bad.len().min(60)]);
        }

        let (t, other) = (Keys::generate(), Keys::generate());
        let d = t.public_key().to_hex();
        let signed = link_code_event_with(&t, &d, &good, 100, 700).expect("event").json;
        assert_eq!(pick_answer_key(vec![signed.clone()], &pk(&t), 200), AnswerOffer::Key(Box::new(kem.clone())));
        assert_eq!(pick_answer_key(Vec::new(), &pk(&t), 200), AnswerOffer::Old);
        assert_eq!(pick_answer_key(vec![signed.clone()], &pk(&t), 701), AnswerOffer::Expired, "expired: never an old app");
        assert_eq!(pick_answer_key(vec![signed.clone()], &pk(&other), 200), AnswerOffer::Old, "another T");
        // Another key under T's old signature, somebody else's event under
        // T's name or under T's d: no key of T.
        let theirs = AnswerOffer::content(one_time_kem(&[8u8; 32]).public_key());
        let mut swapped = signed.clone();
        swapped["content"] = serde_json::json!(theirs);
        let by_other = link_code_event_with(&other, &d, &theirs, 150, 700).expect("event").json;
        let mut renamed = by_other.clone();
        renamed["pubkey"] = serde_json::json!(d);
        let under_other_d = link_code_event_with(&t, &"9c".repeat(32), &theirs, 150, 700).expect("event").json;
        for forged in [swapped, by_other, renamed, under_other_d] {
            assert_eq!(pick_answer_key(vec![forged], &pk(&t), 200), AnswerOffer::Old);
        }
    }

    /// The key event of an answer goes to the relays and comes back with
    /// a real answer; no relay is a transport error, never «an old app».
    #[tokio::test]
    async fn the_key_event_of_an_answer_goes_over_the_relay() {
        let (_relay, relays) = local_relay().await;
        let t = Keys::generate();
        let seed = [11u8; 32];
        assert_eq!(find_answer_key(&relays, &pk(&t)).await.expect("asked"), AnswerOffer::Old);
        let content = AnswerOffer::content(one_time_kem(&seed).public_key());
        let event = link_code_event_with(&t, &t.public_key().to_hex(), &content, now(), now() + 600).expect("event");
        publish(&relays, Some(t.clone()), event).await.expect("published");
        assert_eq!(
            find_answer_key(&relays, &pk(&t)).await.expect("asked"),
            AnswerOffer::Key(Box::new(one_time_kem(&seed).public_key().clone()))
        );
        assert!(matches!(find_answer_key(&[], &pk(&t)).await, Err(MessengerError::Transport(_))));
    }

    /// R3: the key event of an answer goes to every relay of the set, and
    /// one made later replaces the earlier one (its term follows the
    /// request); a relay that never answers does not stop it.
    #[tokio::test]
    async fn the_key_event_of_an_answer_goes_to_every_relay_and_its_later_term_wins() {
        let (_one, mut relays) = local_relay().await;
        let (_two, second) = local_relay().await;
        relays.extend(second.clone());
        let t = Keys::generate();
        let seed = [12u8; 32];
        let content = AnswerOffer::content(one_time_kem(&seed).public_key());
        let at = now();
        let first = link_code_event_with(&t, &t.public_key().to_hex(), &content, at, at + 600).expect("event");
        publish_everywhere(&relays, Some(t.clone()), first).await.expect("published");
        let later = link_code_event_with(&t, &t.public_key().to_hex(), &content, at + 1, at + 2400).expect("event");
        publish_everywhere(&relays, Some(t.clone()), later).await.expect("published");
        for relay in [&relays[..1], &second[..]] {
            let pool = open_pool(relay, None).await.expect("pool");
            let filter = Filter(serde_json::json!({ "kinds": [KIND_LINK_CODE], "authors": [t.public_key().to_hex()] }));
            let found = pool.fetch(&filter, &messenger_core::Scope::Own, FETCH_PATIENCE).await.expect("fetch");
            pool.shutdown().await;
            let terms: Vec<u64> = found
                .into_iter()
                .filter_map(|json| serde_json::from_value::<Event>(json).ok())
                .filter_map(|e| e.tags.expiration().map(|x| x.as_secs()))
                .collect();
            assert_eq!(terms, [u64::try_from(at + 2400).expect("time")], "every relay holds the later one");
        }
        // A relay that is not there: the others take it.
        let mut with_a_dead_one = relays.clone();
        with_a_dead_one.push(RelayConfig {
            url: RelayUrl::parse("ws://127.0.0.1:9").expect("url"),
            read: true,
            write: true,
            api_key: None,
            server_id: None,
        });
        let again = link_code_event_with(&t, &t.public_key().to_hex(), &content, at + 2, at + 2400).expect("event");
        publish_everywhere(&with_a_dead_one, Some(t.clone()), again).await.expect("published");
    }

    /// A relay that counts the events offered to it and refuses the first
    /// `refuse` of them.
    #[derive(Debug)]
    struct Counting {
        seen: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        refuse: usize,
    }

    impl nostr_sdk::local_relay::WritePolicy for Counting {
        fn admit_event<'a>(
            &'a self,
            _: &'a Event,
            _: &'a std::net::SocketAddr,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = nostr_sdk::local_relay::WritePolicyResult> + Send + 'a>> {
            use nostr_sdk::local_relay::WritePolicyResult;
            let n = self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let refuse = n < self.refuse;
            Box::pin(async move {
                if refuse {
                    WritePolicyResult::reject(nostr::message::MachineReadablePrefix::Error, "not now")
                } else {
                    WritePolicyResult::Accept
                }
            })
        }
    }

    async fn counting_relay(refuse: usize) -> (LocalRelay, Vec<RelayConfig>, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        let relay = messenger_testkit::local_relay_with(|| {
            LocalRelay::builder().write_policy(Counting { seen: counter.clone(), refuse })
        })
        .await;
        let url = relay.url().await;
        let url = RelayUrl::parse(url.as_str_without_trailing_slash()).expect("url");
        let config = RelayConfig { url, read: true, write: true, api_key: None, server_id: None };
        (relay, vec![config], seen)
    }

    /// Finding 11 of the re-review: a relay that refuses the first round
    /// gets the event again, and only it — a relay that took it is not
    /// sent it twice; once every connected relay took it, the rounds stop
    /// (a relay that is not there gets no more rounds).
    #[tokio::test]
    async fn the_key_event_goes_again_only_to_the_relays_that_did_not_take_it() {
        use std::sync::atomic::Ordering;
        let (_took, mut relays, took_seen) = counting_relay(0).await;
        let (_late, late, late_seen) = counting_relay(1).await;
        relays.extend(late.clone());
        let t = Keys::generate();
        let content = AnswerOffer::content(one_time_kem(&[13u8; 32]).public_key());
        let at = now();
        let event = link_code_event_with(&t, &t.public_key().to_hex(), &content, at, at + 600).expect("event");
        publish_everywhere(&relays, Some(t.clone()), event).await.expect("published");
        assert_eq!(late_seen.load(Ordering::SeqCst), 2, "refused once, taken the second time");
        assert_eq!(took_seen.load(Ordering::SeqCst), 1, "the relay that took it is not sent it again");

        // A relay that is not there: the connected one took it, no second
        // round.
        let (_alone, mut with_a_dead_one, alone_seen) = counting_relay(0).await;
        with_a_dead_one.push(RelayConfig {
            url: RelayUrl::parse("ws://127.0.0.1:9").expect("url"),
            read: true,
            write: true,
            api_key: None,
            server_id: None,
        });
        let event = link_code_event_with(&t, &t.public_key().to_hex(), &content, at + 1, at + 600).expect("event");
        publish_everywhere(&with_a_dead_one, Some(t.clone()), event).await.expect("published");
        assert_eq!(alone_seen.load(Ordering::SeqCst), 1, "one round");
    }

    /// N12 of the second re-review: a relay that is not there ends the wait
    /// for the pool once its first try failed — not the whole patience —
    /// while the others connected.
    #[tokio::test]
    async fn a_relay_that_is_not_there_ends_the_wait_once_tried() {
        let (_relay, mut relays) = local_relay().await;
        relays.push(RelayConfig {
            url: RelayUrl::parse("ws://127.0.0.1:9").expect("url"),
            read: true,
            write: true,
            api_key: None,
            server_id: None,
        });
        let pool = open_pool(&relays, None).await.expect("pool");
        let settled = settle(&pool, CONNECT_PATIENCE * 8).await;
        let links = pool.links().await;
        pool.shutdown().await;
        assert_eq!(settled, Settled::Tried, "{links:?}");
    }

    /// What has expired is neither taken nor found: a wrap or a code past
    /// its `expiration` (NIP-40).
    #[tokio::test]
    async fn an_expired_wrap_or_code_is_not_kept() {
        let (_relay, relays) = local_relay().await;
        let (old, t) = (Keys::generate(), Keys::generate());
        let past = now() - 10;
        let note = Envelope::new(T_DEVICE_LINK).with("blob", "AQID");
        let stale = keynotes::wrap_note_to_key(&old, &pk(&t), &note.encode(), past - 600, past)
            .expect("wrap");
        assert!(
            publish(&relays, Some(old), stale.wrap).await.is_err(),
            "the relay refuses what has expired"
        );
        assert_eq!(wraps_to(&relays, &t).await, 0);
        let d = "6f".repeat(32);
        let code = keynotes::link_code_event(&t, &d, past - 600, past).expect("code");
        assert!(publish(&relays, Some(t.clone()), code).await.is_err());
        assert_eq!(find_link_code(&relays, &d, None).await.expect("lookup"), None);
    }

    /// Of two codes under one `d`, the later is taken.
    #[tokio::test]
    async fn the_latest_code_under_a_d_wins() {
        let (_relay, relays) = local_relay().await;
        let (first, second) = (Keys::generate(), Keys::generate());
        let d = "7a".repeat(32);
        let at = now();
        for (k, created) in [(&first, at - 5), (&second, at)] {
            let code = keynotes::link_code_event(k, &d, created, at + 600).expect("code");
            publish(&relays, Some(k.clone()), code)
                .await
                .expect("published");
        }
        assert_eq!(
            find_link_code(&relays, &d, None)
                .await
                .expect("lookup")
                .map(|f| f.pubkey),
            Some(pk(&second))
        );
    }

    #[tokio::test]
    async fn no_relay_is_a_transport_error() {
        let err = open_pool(&[], None).await.err();
        assert!(matches!(err, Some(MessengerError::Transport(_))));
        let dead = vec![RelayConfig {
            url: RelayUrl::parse("ws://127.0.0.1:9").expect("url"),
            read: true,
            write: true,
            api_key: None,
            server_id: None,
        }];
        // Given up by its own patience: ten times of it is a hang, not a
        // busy runner.
        let given_up = tokio::time::timeout(CONNECT_PATIENCE * 10, open_pool(&dead, None))
            .await
            .expect("given up by itself");
        assert!(matches!(given_up.err(), Some(MessengerError::Transport(_))));
        assert!(link_qr_svg("veydan://link/ab/abandon")
            .expect("svg")
            .contains(r#"<circle class="logo""#));
    }

    /// The manifest in use names the relay at `url` alone: the relays of
    /// the project, in a test.
    pub(crate) async fn on_the_relay(rt: &MessengerRuntime, url: &str) {
        on_the_relays(rt, &[url]).await;
    }

    /// [`on_the_relay`] with several relays.
    pub(crate) async fn on_the_relays(rt: &MessengerRuntime, urls: &[&str]) {
        let mut m: serde_json::Value =
            serde_json::from_str(messenger_transport::EMBEDDED_MANIFEST_JSON).expect("embedded");
        m["serial"] = (m["serial"].as_u64().expect("serial") + 1).into();
        let relays: Vec<serde_json::Value> = urls
            .iter()
            .enumerate()
            .map(|(n, url)| {
                serde_json::json!({ "id": format!("test-relay-{n}"), "url": url, "regions": ["*"], "read": true, "write": true })
            })
            .collect();
        m["relays"] = serde_json::Value::Array(relays);
        let manifest =
            messenger_transport::Manifest::parse_content(&m.to_string()).expect("manifest");
        rt.relays()
            .adopt_for_test(&manifest, true)
            .await
            .expect("adopted");
    }

    pub(crate) async fn runtime(dir: &std::path::Path) -> MessengerRuntime {
        let cfg = messenger_core::MessengerConfig::new(dir.join("messenger"));
        let secrets = std::sync::Arc::new(messenger_testkit::MemorySecretStore::unlocked());
        MessengerRuntime::start(cfg, secrets).await.expect("start")
    }

    /// The path of the app on two real runtimes: A with an identity and its
    /// servers chosen, B fresh (no identity, servers not chosen yet) on the
    /// relays of the manifest; the code, the note to T sealed by the
    /// identity, the identity imported on B, `device.link.done` heard by A,
    /// both deletions.
    #[tokio::test]
    async fn two_runtimes_link_over_the_relays_of_the_manifest() {
        let (_relay, relays) = local_relay().await;
        let url = relays[0].url.as_str().to_string();
        let (dir_a, dir_b) = (
            tempfile::tempdir().expect("dir"),
            tempfile::tempdir().expect("dir"),
        );
        let a = runtime(dir_a.path()).await;
        crate::servers::use_veydan_offline(&a).await;
        on_the_relay(&a, &url).await;
        crate::testing::log_in(&a).await;
        a.refresh_signer().await.expect("signer");
        let b = runtime(dir_b.path()).await;
        on_the_relay(&b, &url).await;
        assert_eq!(b.relays().servers_mode().await.expect("mode"), None);
        assert_eq!(b.project_relays().await.expect("relays").len(), 1);

        // B: T and its code, then it listens as T.
        let t = Keys::generate();
        let d = "8b".repeat(32);
        let end = now() + 600;
        let code_id = b.publish_link_code(&t, &d, end, None).await.expect("code");
        let mut heard = b.listen_as_key(t.clone(), None).await.expect("listen");

        // A: T behind the code; the note goes sealed by the identity.
        let found = a.find_link_code(&d, None).await.expect("lookup").expect("found");
        assert_eq!(found.pubkey, pk(&t));
        assert_eq!(found.expiration, Some(end as u64));
        let note = Envelope::new(T_DEVICE_LINK).with("blob", "AQID");
        let kept = a
            .send_note_to_key(&found.pubkey, &note, now() + 600)
            .await
            .expect("sent");
        let got = tokio::time::timeout(Duration::from_secs(30), heard.recv())
            .await
            .expect("in time")
            .expect("a note");
        let a_keys = a.identity().load_keys().await.expect("keys");
        assert_eq!(got.note.from, pk(&a_keys), "the sealer is the identity");
        drop(heard);

        // B takes the identity over (no session before the servers are
        // chosen) and tells my devices; A hears it.
        let nsec = a_keys.secret_key().to_secret_hex();
        b.identity().import_nsec(&nsec).await.expect("import");
        assert!(!b.refresh_signer().await.expect("signer"), "no session yet");
        let me = b.identity().get().await.expect("get").expect("an identity");
        assert_eq!(me.pubkey, pk(&a_keys));
        let t_hex = t.public_key().to_hex();
        let done = Envelope::new(T_DEVICE_LINK_DONE).with("t_pub", t_hex.clone());
        b.send_own_note_now(&done).await.expect("done");
        assert!(a
            // The note is on the relay already: the wait ends when it is
            // heard; the bound is only there so that a lost note fails.
            .await_own_note(T_DEVICE_LINK_DONE, "t_pub", &t_hex, now() + 120)
            .await
            .expect("waited"));
        assert!(
            !a.await_own_note(T_DEVICE_LINK_DONE, "t_pub", &"cd".repeat(32), now() + 1)
                .await
                .expect("waited"),
            "another T is not this link"
        );

        // A deletes its wrap, B its code.
        a.delete_events(&kept.wrapper, std::slice::from_ref(&kept.wrap.id), 1059)
            .await
            .expect("deleted");
        assert_eq!(
            wraps_to(&relays, &t).await,
            0,
            "the wrap with the nsec is gone"
        );
        b.delete_events(&t, &[code_id], KIND_LINK_CODE)
            .await
            .expect("deleted");
        assert_eq!(a.find_link_code(&d, None).await.expect("lookup"), None);
        a.shutdown().await;
        b.shutdown().await;
    }
}
