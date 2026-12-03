// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The smoke of the stand: two accounts write to each other through the
//! relay, each by its own proxy, and the history outlives a restart and a
//! kill. When
//! it fails, the stand is broken, not the messenger.

use crate::probe::{ensure, Log, Outcome, Probe};
use crate::Stand;
use async_trait::async_trait;
use messenger_runtime::DmAction;
use nostr::key::Keys;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(30);
const FROM_A: &str = "hello from a";
const FROM_B: &str = "hello from b";

pub struct SmokeDm;

#[async_trait]
impl Probe for SmokeDm {
    fn name(&self) -> &str {
        "smoke_dm"
    }

    fn audit_ref(&self) -> &str {
        "harness"
    }

    fn about(&self) -> &str {
        "a and b exchange a text each way; b restarts, a is killed, both keep the history"
    }

    async fn run(&self, stand: &mut Stand, log: &mut Log) -> Outcome {
        body(stand, log).await.into()
    }
}

async fn body(stand: &mut Stand, log: &mut Log) -> Result<(), String> {
    log.step("start a and b");
    let mut a = stand.device("a", &Keys::generate()).await?;
    let mut b = stand.device("b", &Keys::generate()).await?;
    let (a_hex, b_hex) = (a.pubkey_hex(), b.pubkey_hex());

    // A stranger's first text: it lands at b as a request.
    log.step("a writes to b");
    a.rt()
        .dm_send_text(&b_hex, FROM_A, None)
        .await
        .map_err(|e| format!("a: send: {e}"))?;
    log.step("b receives");
    b.wait_until("a's text", WAIT, || async {
        b.texts_with(&a_hex).await.iter().any(|t| t == FROM_A)
    })
    .await?;
    log.note(
        "a->b",
        b.texts_with(&a_hex)
            .await
            .iter()
            .filter(|t| *t == FROM_A)
            .count(),
    );

    log.step("b accepts and answers");
    b.rt()
        .dm_act(&a_hex, DmAction::Accept)
        .await
        .map_err(|e| format!("b: accept: {e}"))?;
    b.rt()
        .dm_send_text(&a_hex, FROM_B, None)
        .await
        .map_err(|e| format!("b: send: {e}"))?;
    log.step("a receives");
    a.wait_until("b's answer", WAIT, || async {
        a.texts_with(&b_hex).await.iter().any(|t| t == FROM_B)
    })
    .await?;
    log.note(
        "b->a",
        a.texts_with(&b_hex)
            .await
            .iter()
            .filter(|t| *t == FROM_B)
            .count(),
    );

    log.step("b restarts");
    let before = b.proxy().counters().connections;
    b.restart().await?;
    log.note("reconnects", b.proxy().counters().connections - before);

    log.step("b keeps the history");
    let texts = b.texts_with(&a_hex).await;
    ensure(
        texts.iter().any(|t| t == FROM_A) && texts.iter().any(|t| t == FROM_B),
        format!("b after the restart has {texts:?}"),
    )?;

    // The kill of the harness works too: a comes back on its folder.
    log.step("a is killed and comes back");
    a.kill_and_restart().await?;
    let texts = a.texts_with(&b_hex).await;
    ensure(
        texts.iter().any(|t| t == FROM_A) && texts.iter().any(|t| t == FROM_B),
        format!("a after the kill has {texts:?}"),
    )?;

    log.step("the proxies carried it");
    for d in [&a, &b] {
        let c = d.proxy().counters();
        ensure(
            c.connections > 0
                && c.frames_to_relay > 0
                && c.frames_to_client > 0
                && c.reqs > 0
                && c.events_to_client > 0,
            format!("{}: the proxy counted {c:?}", d.name()),
        )?;
    }
    ensure(
        b.proxy().counters().connections > 1,
        "b did not connect again after its restart",
    )?;
    Ok(())
}
