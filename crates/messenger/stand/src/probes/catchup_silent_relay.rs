// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Audit 4.1 (and 2.2): the catch-up of the DM inbox counts a relay that
//! is connected but never answers as done. The reconciliation's Negentropy
//! probe times out, its plain REQ times out too and the relay is left out
//! of the answered, yet the call is `Ok`, and the session moves the inbox
//! cursor to the start of the session. The live subscription asked in the
//! same silence had its stored answer swallowed, and nothing asks again
//! until the next start: what came while the device was away is skipped.
//!
//! `a` and `b` share a chat; `b` is closed, `a` writes three texts, `b`
//! opens again behind a proxy muted from its first frame until the session
//! has called the silent catch-up done (`history.synced`) and is let hear
//! again. Correct: the three texts reach `b` without another start.
//!
//! The cursor's move is noted, not checked: here it loses nothing, as the
//! next catch-up starts `DM_LIVE_MARGIN_SECS` (two days and ten minutes)
//! before it; the days lost of the audit need a longer absence.

use crate::probe::{Log, Outcome, Probe};
use crate::Device;
use crate::Stand;
use async_trait::async_trait;
use messenger_runtime::DmAction;
use nostr::key::Keys;
use nostr_sdk::prelude::{Filter, Kind, PublicKey};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);
/// The cursor of the DM inbox of the home set:
/// `messenger_ingress::filters::CURSOR_DM_INBOX` under
/// `cursors::of_server(None)` (the stand does not depend on the ingress).
const CURSOR_DM_INBOX: &str = "dm-inbox";
/// The longest the relay stays silent for `b`: more than the read of the
/// list (`WAIT_FOR_RELAY` 5 s + `FETCH_PATIENCE` 5 s, runtime/src/
/// relations.rs) before the catch-up, plus `NEGENTROPY_PROBE_TIMEOUT` (4 s)
/// and `HISTORY_FETCH_TIMEOUT` (20 s) of transport/src/pool.rs. Ended as
/// soon as the cursor moved: the catch-up was counted.
const MUTE_MAX: Duration = Duration::from_secs(60);
/// How long the texts have to reach `b` once the relay speaks again.
const ARRIVE_WAIT: Duration = Duration::from_secs(60);
/// `messenger_runtime::session::UI_EVENT_HISTORY_SYNCED`: a catch-up the
/// session called done.
const HISTORY_SYNCED: &str = "history.synced";
/// Between the two starts of `b`, so that they fall in two seconds.
const START_GAP: Duration = Duration::from_secs(2);
const TEXTS: [&str; 3] = ["while away 1", "while away 2", "while away 3"];

pub struct CatchupSilentRelay;

#[async_trait]
impl Probe for CatchupSilentRelay {
    fn name(&self) -> &str {
        "catchup_silent_relay"
    }

    fn audit_ref(&self) -> &str {
        "NET-4.1"
    }

    fn about(&self) -> &str {
        "b opens on a relay silent through its catch-up: the texts sent while it was away still arrive, no restart"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

async fn cursor(d: &Device) -> Option<i64> {
    messenger_store::cursors::get(
        d.store(),
        CURSOR_DM_INBOX,
        messenger_store::cursors::of_server(None),
    )
    .await
    .ok()
    .flatten()
}

fn shown(c: Option<i64>) -> serde_json::Value {
    c.map_or(serde_json::Value::Null, Into::into)
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("a and b make a chat");
    let a = stand.device("a", &Keys::generate()).await?;
    let mut b = stand.device("b", &Keys::generate()).await?;
    let (a_hex, b_hex) = (a.pubkey_hex(), b.pubkey_hex());
    a.rt()
        .dm_send_text(&b_hex, "hello from a", None)
        .await
        .map_err(|e| format!("a: send: {e}"))?;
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
    b.rt()
        .dm_send_text(&a_hex, "hello from b", None)
        .await
        .map_err(|e| format!("b: send: {e}"))?;
    a.wait_until("b's answer", WAIT, || async {
        a.texts_with(&b_hex)
            .await
            .iter()
            .any(|t| t == "hello from b")
    })
    .await?;
    // The first catch-up of b is done once its cursor is set.
    b.wait_until("the first catch-up counted", WAIT, || async {
        cursor(&b).await.is_some()
    })
    .await?;
    let first = cursor(&b).await;
    log.note("cursor_first_session", shown(first));

    log.step("b is closed; a writes three texts");
    b.stop().await;
    let to_b = PublicKey::from_hex(&b_hex).map_err(|e| e.to_string())?;
    let wraps = || async {
        stand
            .relay()
            .events(Filter::new().kind(Kind::GiftWrap).pubkey(to_b))
            .await
            .len()
    };
    let wraps_before = wraps().await;
    for text in TEXTS {
        a.rt()
            .dm_send_text(&b_hex, text, None)
            .await
            .map_err(|e| format!("a: send: {e}"))?;
    }
    a.wait_until("three more wraps to b on the relay", WAIT, || async {
        wraps().await >= wraps_before + TEXTS.len()
    })
    .await?;
    log.note("wraps_to_b", format!("{wraps_before} -> {}", wraps().await));

    // The cursor is a second: the second start must fall in another one
    // for its move to show.
    tokio::time::sleep(START_GAP).await;

    log.step("b opens on a silent relay");
    let synced_before = b.ui_seen(HISTORY_SYNCED);
    let errors_before = b.ui_seen("error");
    b.proxy().mute(true);
    b.restart().await?;
    // Done or failed, the catch-up of this start tells it; the silence
    // ends either way at `MUTE_MAX`.
    let ended = b
        .wait_until(
            "the catch-up of the silent start ended",
            MUTE_MAX,
            || async {
                b.ui_seen(HISTORY_SYNCED) > synced_before
                    || !errors_since(&b, errors_before).is_empty()
            },
        )
        .await;
    let synced = b.ui_seen(HISTORY_SYNCED) - synced_before;
    let muted = cursor(&b).await;
    log.note("cursor_after_silent_sync", shown(muted));
    log.note("silent_sync_ended", ended.is_ok());
    log.note("silent_sync_called_done", synced);
    log.note("b_muted_frames", b.proxy().counters().muted);

    log.step("the relay speaks again; the texts arrive");
    b.proxy().mute(false);
    let arrived = b
        .wait_until("the three texts", ARRIVE_WAIT, || has_all(&b, &a_hex))
        .await;
    let got = b.texts_with(&a_hex).await;
    let end = cursor(&b).await;
    log.note("cursor_end", shown(end));
    log.note(
        "texts_arrived",
        TEXTS.iter().filter(|t| got.iter().any(|g| g == *t)).count(),
    );
    let errors = errors_since(&b, errors_before);
    log.note("errors_second_start", errors.join(" | "));
    if arrived.is_ok() {
        return Ok(());
    }

    // Not part of the check, and no step of its own, so that the failure
    // is told at the step above: a start on a relay that answers brings
    // the texts, so they were there to be asked for all along.
    b.restart().await?;
    let by_restart = b
        .wait_until("the three texts", WAIT, || has_all(&b, &a_hex))
        .await
        .is_ok();
    log.note("a_restart_brings_them", by_restart);
    Err(format!(
        "the texts sent while b was away did not come in {} s after the relay spoke again, \
         with no restart: b had {got:?}; the catch-up of the silent start was called done \
         {synced} time(s) with errors {errors:?}, the inbox cursor went {first:?} -> {muted:?}, \
         and nothing asked again; a restart brings them: {by_restart}",
        ARRIVE_WAIT.as_secs()
    ))
}

/// Whether every text of `TEXTS` is in the chat with `peer`.
async fn has_all(d: &Device, peer: &str) -> bool {
    let got = d.texts_with(peer).await;
    TEXTS.iter().all(|t| got.iter().any(|g| g == t))
}

/// The errors the UI was told after the first `skip`.
fn errors_since(d: &Device, skip: usize) -> Vec<String> {
    d.ui_log()
        .iter()
        .filter(|e| e.name == "error")
        .skip(skip)
        .map(|e| e.payload.to_string())
        .collect()
}
