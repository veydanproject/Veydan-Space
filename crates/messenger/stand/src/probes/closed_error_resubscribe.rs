// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Audit §4.3: nostr-sdk drops for good a subscription the relay closes
//! with `error:` (and `invalid:`, `blocked:`, an unknown prefix), and
//! sends again one closed with `rate-limited:` only at the next reconnect;
//! the pool's forwarder looks at a CLOSED only for the access of a private
//! server. vrelay closes with `error: the stored events could not be read,
//! ask again` when its store fails a read: after one such hiccup the inbox
//! of the device is deaf until the app is restarted.
//!
//! The relay's CLOSED is played by the proxy: the relay really stops the
//! subscription (a CLOSE as if from b), and b hears the CLOSED. The
//! `rate-limited:` case is written down, not judged; the `error:` case
//! must bring a's next text within `HEAR`.

use crate::probe::{Log, Outcome, Probe};
use crate::{Device, Stand, StandRelay};
use async_trait::async_trait;
use messenger_runtime::DmAction;
use nostr::key::Keys;
use nostr_sdk::prelude::{Filter, Kind, SingleLetterTag};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);
/// How long a's text may take to reach b after the CLOSED.
const HEAR: Duration = Duration::from_secs(45);
/// The live inbox (`messenger_ingress::filters::SUB_DM_LIVE`).
const SUB: &str = "dm-live";
const ERROR: &str = "error: the stored events could not be read, ask again";
const RATE_LIMITED: &str = "rate-limited: slow down";

pub struct ClosedErrorResubscribe;

#[async_trait]
impl Probe for ClosedErrorResubscribe {
    fn name(&self) -> &str {
        "closed_error_resubscribe"
    }

    fn audit_ref(&self) -> &str {
        "NET-4.3"
    }

    fn about(&self) -> &str {
        "the relay closes b's live inbox with `error: … ask again`; b must ask again and hear a's next text"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

/// What one CLOSED did to b's live inbox.
struct Closed {
    /// a's wrap reached the relay.
    on_relay: bool,
    heard: bool,
    /// REQs of b for kind 1059 after the CLOSED.
    new_reqs: usize,
    /// b's own socket opened again (its subscriptions sent anew on another
    /// connection); a's connections to b's inbox relay, which is b's proxy
    /// too, are not counted.
    reconnected: bool,
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("a and b talk, b accepts a");
    let a = stand.device("a", &Keys::generate()).await?;
    let mut b = stand.device("b", &Keys::generate()).await?;
    let (a_hex, b_hex) = (a.pubkey_hex(), b.pubkey_hex());
    send(&a, &b_hex, "hello from a").await?;
    b.wait_until("a's first text", WAIT, || async {
        b.texts_with(&a_hex)
            .await
            .iter()
            .any(|t| t == "hello from a")
    })
    .await?;
    b.rt()
        .dm_act(&a_hex, DmAction::Accept)
        .await
        .map_err(|e| format!("b: accept: {e}"))?;
    send(&b, &a_hex, "hello from b").await?;
    a.wait_until("b's answer", WAIT, || async {
        a.texts_with(&b_hex)
            .await
            .iter()
            .any(|t| t == "hello from b")
    })
    .await?;

    // Written down only: nostr-sdk sends it again at a reconnect, and the
    // probe does not judge what the relay's limit should cost.
    log.step("the relay closes b's inbox: rate-limited");
    let r = close_and_send(
        stand.relay(),
        &a,
        &b,
        RATE_LIMITED,
        "after the rate-limited",
    )
    .await?;
    log.note("rate_limited_heard", r.heard);
    log.note("rate_limited_new_reqs", r.new_reqs);
    log.note("rate_limited_reconnected", r.reconnected);

    // A fresh session, so the inbox is live again whatever came of it.
    log.step("b restarts");
    b.restart().await?;

    log.step("the relay closes b's inbox: error");
    let e = close_and_send(stand.relay(), &a, &b, ERROR, "after the closed").await?;
    log.note("error_on_relay", e.on_relay);
    log.note("error_heard", e.heard);
    log.note("error_new_reqs", e.new_reqs);
    log.note("error_reconnected", e.reconnected);
    if !e.heard {
        return Err(format!(
            "b did not get a's text {} s after its relay closed `{SUB}` with «{ERROR}» \
             (the wrap {} on the relay): {} new REQ of kind 1059, b's socket {} — the \
             subscription is gone for good",
            HEAR.as_secs(),
            if e.on_relay { "is" } else { "is not" },
            e.new_reqs,
            if e.reconnected {
                "reconnected"
            } else {
                "stayed"
            },
        ));
    }
    Ok(())
}

/// The relay stops b's live inbox and says why with `reason`; 2 s later a
/// writes `text`. Whether b hears it within `HEAR`, and what b did.
async fn close_and_send(
    relay: &StandRelay,
    a: &Device,
    b: &Device,
    reason: &str,
    text: &str,
) -> Result<Closed, String> {
    let subs = b.proxy().subscriptions();
    let live = subs
        .iter()
        .rev()
        .find(|s| s.id == SUB && s.asks_kind(1059) && !s.closed)
        .ok_or_else(|| format!("b has no open `{SUB}` among its REQs: {subs:?}"))?;
    let (since_ms, conn) = (live.at_ms, live.conn);
    let inbox = Filter::new()
        .kind(Kind::GiftWrap)
        .custom_tag(SingleLetterTag::LOWERCASE_P, b.pubkey_hex());
    let wraps = relay.events(inbox.clone()).await.len();
    let close = serde_json::json!(["CLOSE", SUB]).to_string();
    let closed = serde_json::json!(["CLOSED", SUB, reason]).to_string();
    if b.proxy().inject_to_relay(&close) == 0 || b.proxy().inject_to_client(&closed) == 0 {
        return Err("b's proxy has no open connection to close the inbox on".into());
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    send(a, &b.pubkey_hex(), text).await?;
    let on_relay = crate::wait_until("a's wrap on the relay", WAIT, || async {
        relay.events(inbox.clone()).await.len() > wraps
    })
    .await
    .is_ok();
    let a_hex = a.pubkey_hex();
    let heard = b
        .wait_until(text, HEAR, || async {
            b.texts_with(&a_hex).await.iter().any(|t| t == text)
        })
        .await
        .is_ok();
    let after: Vec<_> = b
        .proxy()
        .subscriptions()
        .into_iter()
        .filter(|s| s.at_ms > since_ms)
        .collect();
    Ok(Closed {
        on_relay,
        heard,
        new_reqs: after.iter().filter(|s| s.asks_kind(1059)).count(),
        reconnected: after.iter().any(|s| s.conn != conn && s.id == "relations"),
    })
}

async fn send(from: &Device, to: &str, text: &str) -> Result<(), String> {
    from.rt()
        .dm_send_text(to, text, None)
        .await
        .map(|_| ())
        .map_err(|e| format!("{}: send: {e}", from.name()))
}
