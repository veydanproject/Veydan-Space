// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The seam [`PqAccount`]: the post-quantum secret of the account as the
//! module `cloud` may carry it (internal/pq-plan.md, task 2д-2;
//! internal/messenger-wire.md §2a). The rules are the runtime's
//! (`messenger_runtime::pqaccount`): which device may hand the secret on,
//! what is checked before one is taken. This file speaks the words of the
//! seams and tells the module when to look at its copies again.

use std::sync::Arc;

use messenger_runtime::pqaccount::{self, PqHolding, PqOrigin};
use messenger_runtime::MessengerRuntime;
use tauri::{AppHandle, Manager};
use tokio::sync::{broadcast, mpsc};
use veydan_shell::seams::{
    code, CloudError, PqAccount, PqAdopted, PqCarried, PqHeld, PqRoad, SeamFuture, VaultKey, VaultKeys, VaultNote,
};
use zeroize::Zeroizing;

use crate::cloud_link::from_runtime;
use crate::commands::MessengerState;

/// How many «look again» wait for a slow listener: one is as good as many.
const CHANGES_QUEUE: usize = 4;

/// The seam over the running messenger of the app.
pub struct PqSeam {
    app: AppHandle,
    changed: broadcast::Sender<()>,
}

impl PqSeam {
    pub fn new(app: AppHandle) -> Self {
        Self { app, changed: broadcast::channel(CHANGES_QUEUE).0 }
    }

    fn runtime(&self) -> Result<Arc<MessengerRuntime>, CloudError> {
        let state = self
            .app
            .try_state::<MessengerState>()
            .ok_or_else(|| CloudError::new(code::MESSENGER_STOPPED, "the messenger is not in the product"))?;
        state.runtime().map_err(|e| CloudError::new(code::MESSENGER_STOPPED, e.to_string()))
    }
}

/// The secret or the standing of this device changed: whoever keeps a copy
/// of the account (the escrow of the module `cloud`) looks at it again.
/// Called by the commands that change the secret and by the forwarder of
/// the runtime's events on `pq.state`.
pub fn poke(app: &AppHandle) {
    if let Some(seam) = app.try_state::<Arc<PqSeam>>() {
        let _ = seam.changed.send(());
    }
}

/// A secret brought to this device, taken by the rules of the runtime
/// (`MessengerRuntime::pq_adopt`), in the words of the seams. `road`: how
/// it came, kept for the status (`PqStatus::origin`); `None` when the
/// caller names none.
pub(crate) async fn adopt(rt: &MessengerRuntime, pq: PqCarried, road: Option<PqRoad>) -> Result<PqAdopted, CloudError> {
    let taken = match road {
        Some(PqRoad::Link) => rt.pq_adopt_from(&pq.secret, pq.generation, PqOrigin::Link).await,
        Some(PqRoad::Words) => rt.pq_adopt_from(&pq.secret, pq.generation, PqOrigin::Words).await,
        None => rt.pq_adopt(&pq.secret, pq.generation).await,
    };
    match taken.map_err(from_runtime)? {
        pqaccount::PqAdopted::Installed { .. } => {
            // The push handler opens hybrid wraps with the secret: its
            // copy of the keys follows at once.
            crate::commands::push::lock_changed();
            Ok(PqAdopted::Installed)
        }
        pqaccount::PqAdopted::Refused(word) => Ok(PqAdopted::Refused(word.to_string())),
    }
}

/// What the device may hand on, in the words of the seams.
async fn held(rt: &MessengerRuntime) -> Result<PqHeld, CloudError> {
    Ok(match rt.pq_holding().await.map_err(from_runtime)? {
        PqHolding::None => PqHeld::None,
        PqHolding::Unconfirmed { record_gen } => PqHeld::Unconfirmed { record_generation: record_gen },
        PqHolding::Secret(carried) => {
            PqHeld::Secret(PqCarried { generation: carried.generation, secret: Zeroizing::new(*carried.secret()) })
        }
    })
}

/// Whether an account that just came to this device is left to be
/// confirmed, and under which generation of its record: asked of the
/// relays now when nothing was brought (`asked`: a secret that was
/// brought asked them already). And whether that could not be told: the
/// relays did not answer and the device knows of no record and holds no
/// secret — neither «to be confirmed» nor «no protection» (seventh
/// review, S17).
pub(crate) async fn unconfirmed(rt: &MessengerRuntime, asked: bool) -> (Option<u32>, bool) {
    let silent = !asked && !rt.pq_look_answered().await.is_ok_and(|(_, answered)| answered);
    match rt.pq_holding().await {
        Ok(PqHolding::Unconfirmed { record_gen }) => (Some(record_gen), false),
        Ok(PqHolding::Secret(_)) => (None, false),
        _ => (None, silent),
    }
}

impl PqAccount for PqSeam {
    fn account(&self) -> SeamFuture<'_, String> {
        Box::pin(async move {
            let rt = self.runtime()?;
            let identity = rt.identity().get().await.map_err(from_runtime)?;
            identity
                .map(|i| i.pubkey.as_hex().to_string())
                .ok_or_else(|| CloudError::new(code::NO_IDENTITY, "no identity on this device"))
        })
    }

    fn held(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move { held(&*self.runtime()?).await })
    }

    fn look(&self) -> SeamFuture<'_, PqHeld> {
        Box::pin(async move {
            let rt = self.runtime()?;
            // The relays as they answer now, when they do; what is kept
            // decides otherwise.
            let _ = rt.pq_look().await;
            held(&rt).await
        })
    }

    fn escrow_noted<'a>(&'a self, generation: u32, withheld: Option<&'a str>) -> SeamFuture<'a, ()> {
        Box::pin(async move { self.runtime()?.pq_escrow_noted(generation, withheld).await.map_err(from_runtime) })
    }

    fn escrow_replaced(&self) -> SeamFuture<'_, ()> {
        Box::pin(async move { self.runtime()?.pq_escrow_replaced().await.map_err(from_runtime) })
    }

    fn vault_keys(&self) -> SeamFuture<'_, VaultKeys> {
        Box::pin(async move {
            let keys = self.runtime()?.pq_vault_keys().await.map_err(from_runtime)?;
            let key = |k: &pqaccount::PqVaultKey| VaultKey { generation: k.generation, key: Zeroizing::new(*k.key()) };
            Ok(VaultKeys {
                current: keys.current.as_ref().map(key),
                earlier: keys.earlier.iter().map(key).collect(),
                leak_before: keys.leak_before,
            })
        })
    }

    fn fresh(&self) -> SeamFuture<'_, Option<PqHeld>> {
        Box::pin(async move {
            let rt = self.runtime()?;
            let (_, answered) = rt.pq_look_answered().await.map_err(from_runtime)?;
            match answered {
                true => held(&rt).await.map(Some),
                false => Ok(None),
            }
        })
    }

    fn vault_noted<'a>(&'a self, note: &'a VaultNote) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let vault = pqaccount::PqVault {
                vault: note.vault.clone(),
                closed: note.closed,
                exposed: note.exposed.clone(),
                bound: note.bound,
                moved_at: note.moved_at,
            };
            self.runtime()?.pq_vault_noted(&vault).await.map_err(from_runtime)
        })
    }

    fn settled(&self) -> SeamFuture<'_, bool> {
        Box::pin(async move {
            let state = self.runtime()?.pq_state().await.map_err(from_runtime)?;
            Ok(state == messenger_runtime::PqState::Ready)
        })
    }

    fn settled_as<'a>(&'a self, mark: &'a str) -> SeamFuture<'a, bool> {
        Box::pin(async move {
            self.runtime()?
                .pq_settled_as(mark)
                .await
                .map_err(from_runtime)
        })
    }

    fn key_mark<'a>(&'a self, pq: &'a PqCarried) -> SeamFuture<'a, Option<String>> {
        Box::pin(async move { Ok(Some(pqaccount::key_mark(&pq.secret))) })
    }

    // What the copies made here carry of the secret of the account: 0 while
    // this device keeps a secret the account does not stand for (№23 of the
    // review of 2026-12-12), so that its card does not tell the others of a
    // copy of the account's key under the same number.
    fn backup_generation(&self) -> SeamFuture<'_, Option<u32>> {
        Box::pin(async move { Ok(self.runtime()?.pq_status().await.map_err(from_runtime)?.backup_carried()) })
    }

    fn escrow_generation(&self) -> SeamFuture<'_, Option<u32>> {
        Box::pin(async move { Ok(self.runtime()?.pq_status().await.map_err(from_runtime)?.escrow_carried()) })
    }

    fn hold_enabling(&self) -> Box<dyn std::any::Any + Send + Sync> {
        match self.runtime() {
            Ok(rt) => Box::new(rt.pq_auto_hold()),
            Err(_) => Box::new(()),
        }
    }

    fn adopt(&self, pq: PqCarried) -> SeamFuture<'_, PqAdopted> {
        Box::pin(async move {
            let rt = self.runtime()?;
            let adopted = adopt(&rt, pq, None).await?;
            poke(&self.app);
            Ok(adopted)
        })
    }

    fn adopt_by(&self, pq: PqCarried, road: PqRoad) -> SeamFuture<'_, PqAdopted> {
        Box::pin(async move {
            let rt = self.runtime()?;
            let adopted = adopt(&rt, pq, Some(road)).await?;
            poke(&self.app);
            Ok(adopted)
        })
    }

    fn changes(&self) -> SeamFuture<'_, mpsc::Receiver<()>> {
        Box::pin(async move {
            let mut heard = self.changed.subscribe();
            let (tx, rx) = mpsc::channel(CHANGES_QUEUE);
            tauri::async_runtime::spawn(async move {
                loop {
                    let next = tokio::select! {
                        _ = tx.closed() => break,
                        next = heard.recv() => next,
                    };
                    match next {
                        // One waiting is enough: a full queue drops the rest.
                        Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => {
                            if let Err(mpsc::error::TrySendError::Closed(())) = tx.try_send(()) {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
            Ok(rx)
        })
    }
}
