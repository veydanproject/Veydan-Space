// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! An escrow of the twelve words written over by a device that still
//! names a vault before the one of this device (internal/pq-plan.md §11,
//! row 133; internal/cloud-recovery.md 14.3).
//!
//! After a re-creation of the sync vault every device that moved writes
//! an escrow that names the vault made anew. A device with the same words
//! that never moves — an app of before the re-creation, which does not
//! read the pointer of the root — writes its own again at its daily
//! check, naming the vault before. The last one to write wins: once the
//! vault before is deleted, the words restored from such an escrow lead
//! to a vault that is gone.
//!
//! The guard is at the server: it refuses a write of an app that does not
//! read the version of the escrow that stands (`spec/vstore.md` §8,
//! `escrow::READS_HEADER`), so an escrow of version 2 is not written over
//! by an older build. This module is the second line, for what the server
//! lets through — an escrow of version 1 under the words (no device with
//! the words holds the secret of the account), a host not updated yet.
//!
//! Every look of the escrow in force goes through here ([`refresh`],
//! [`refresh_announcing`], [`check`], [`settle_before_issue`]): the same
//! functions of `escrow`, over a store that keeps what the look read.
//! When that is an object this device neither wrote nor read before, of
//! the format of before (version 1), and it names a vault before the one
//! this device is bound to, the vault is told (`vault::note_escrow_read`):
//! its status carries `escrow_old_build`, the next look of the vault says
//! so in its origin, where every device of the vault reads it
//! (`Origin::escrow_over`), and the deletion of the old vault (step 9 of
//! a re-creation) waits while it stands — until a lift is written beside
//! it: by the device that issues the words anew, or on the person's word
//! that the device is updated or gone. No time lifts it, and neither does
//! its absence from an origin: a device that knows the sign puts it in
//! again (`vault::settle_over`).

use std::sync::Mutex;

use veydan_recovery::AuthKey;
use veydan_shell::seams::{CloudError, LockBox, SeamFuture};

use crate::escrow::{self, EscrowStore, HeldEscrows, PutWords, Sources};

/// What a look did at the address of the words: the answer of its
/// `HEAD`, the object its `GET` read, the object a `PUT` of it stored.
#[derive(Default)]
struct Seen {
    /// The `ETag` of the `HEAD`; `Some(None)`: nothing stands there.
    head: Option<Option<String>>,
    read: Option<Vec<u8>>,
    wrote: Option<Vec<u8>>,
}

/// The store of the escrows, keeping what a look saw and did there.
struct Seeing<'a> {
    inner: &'a dyn EscrowStore,
    seen: Mutex<Seen>,
}

impl<'a> Seeing<'a> {
    fn of(inner: &'a dyn EscrowStore) -> Self {
        Seeing { inner, seen: Mutex::new(Seen::default()) }
    }

    fn note(&self, with: impl FnOnce(&mut Seen)) {
        with(&mut self.seen.lock().unwrap_or_else(|e| e.into_inner()));
    }

    fn seen(self) -> Seen {
        self.seen.into_inner().unwrap_or_else(|e| e.into_inner())
    }
}

impl EscrowStore for Seeing<'_> {
    fn put<'a>(&'a self, address: &'a str, body: &'a [u8]) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.inner.put(address, body).await?;
            self.note(|seen| seen.wrote = Some(body.to_vec()));
            Ok(())
        })
    }
    // Every write with a word of the address (`alone`, `keep`, `replace`)
    // comes through this one: handed on with its words, never as a plain
    // `put`, which would replace an escrow unseen.
    fn put_with<'a>(&'a self, address: &'a str, body: &'a [u8], words: PutWords<'a>) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.inner.put_with(address, body, words).await?;
            self.note(|seen| seen.wrote = Some(body.to_vec()));
            Ok(())
        })
    }
    fn get<'a>(&'a self, auth: &'a AuthKey) -> SeamFuture<'a, Vec<u8>> {
        Box::pin(async move {
            let bytes = self.inner.get(auth).await?;
            self.note(|seen| seen.read = Some(bytes.clone()));
            Ok(bytes)
        })
    }
    fn head<'a>(&'a self, address: &'a str) -> SeamFuture<'a, Option<String>> {
        Box::pin(async move {
            let etag = self.inner.head(address).await?;
            self.note(|seen| seen.head = Some(etag.clone()));
            Ok(etag)
        })
    }
    fn held(&self) -> SeamFuture<'_, Option<HeldEscrows>> {
        self.inner.held()
    }
    fn head_held<'a>(&'a self, address: &'a str) -> SeamFuture<'a, (Option<String>, Option<HeldEscrows>)> {
        Box::pin(async move {
            let (etag, held) = self.inner.head_held(address).await?;
            self.note(|seen| seen.head = Some(etag.clone()));
            Ok((etag, held))
        })
    }
    fn delete<'a>(&'a self, address: &'a str) -> SeamFuture<'a, bool> {
        self.inner.delete(address)
    }
}

/// The sha256 of the object this device wrote or read last at the address
/// of its words, when it knows one.
async fn known(boxed: &dyn LockBox) -> Option<String> {
    escrow::load_state(boxed).await.ok().flatten().and_then(|s| s.sealed_sha256)
}

/// `escrow::refresh`, and what it read told to the vault.
pub async fn refresh(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    force: bool,
) -> Result<bool, CloudError> {
    let before = known(boxed).await;
    let seeing = Seeing::of(store);
    let out = escrow::refresh(sources, &seeing, boxed, force).await;
    judge(sources, boxed, before, seeing.seen()).await;
    out
}

/// `escrow::refresh_announcing`, and what it read told to the vault.
pub async fn refresh_announcing(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
    k: u8,
    n: u8,
    hybrid: bool,
) -> Result<bool, CloudError> {
    let before = known(boxed).await;
    let seeing = Seeing::of(store);
    let out = escrow::refresh_announcing(sources, &seeing, boxed, k, n, hybrid).await;
    judge(sources, boxed, before, seeing.seen()).await;
    out
}

/// `escrow::settle_before_issue`, and what it read told to the vault.
pub async fn settle_before_issue(
    sources: &Sources<'_>,
    store: &dyn EscrowStore,
    boxed: &dyn LockBox,
) -> Result<(), CloudError> {
    let before = known(boxed).await;
    let seeing = Seeing::of(store);
    let out = escrow::settle_before_issue(sources, &seeing, boxed).await;
    judge(sources, boxed, before, seeing.seen()).await;
    out
}

/// `escrow::check`, and what it read told to the vault.
pub async fn check(sources: &Sources<'_>, store: &dyn EscrowStore, boxed: &dyn LockBox) -> Result<bool, CloudError> {
    let before = known(boxed).await;
    let seeing = Seeing::of(store);
    let out = escrow::check(sources, &seeing, boxed).await;
    judge(sources, boxed, before, seeing.seen()).await;
    out
}

/// What a look saw, told to the vault. `seen.read`: the object the look
/// took from the server, when it took one; `before`: the sha256 of the
/// one this device knew. An object that is not that one was written by
/// another device with the same words: the vault it names and the
/// version of its format are told (`vault::note_escrow_read`).
///
/// And the escrow that stands there now, with the vault it names
/// (`vault::note_escrow_standing`): the object this look stored, or the
/// one it read, or — when its `HEAD` named an object and nothing was read
/// or written — that object by its hash, whose vault is known if an
/// earlier look opened it. A creator of a re-creation whose write was
/// refused goes by it (`recreate::escrow_moved`). A look that did not
/// reach the server tells nothing of it.
async fn judge(sources: &Sources<'_>, boxed: &dyn LockBox, before: Option<String>, seen: Seen) {
    let Ok(Some(rk)) = escrow::load_rk(boxed).await else {
        return;
    };
    let Ok(address) = escrow::address_of_key(&rk) else {
        return;
    };
    // An object this device knew by its sha256 is its own write or one it
    // read already; a device that knew none cannot tell whose it is.
    let read = match &seen.read {
        Some(bytes) => escrow::open_any(&rk, bytes.clone()).await.ok().map(|plain| (escrow::sha256_hex(bytes), plain)),
        None => None,
    };
    let foreign = read.as_ref().filter(|(sha256, _)| before.as_ref().is_some_and(|b| !b.eq_ignore_ascii_case(sha256)));
    let told = foreign
        .map(|(_, plain)| crate::vault::EscrowRead { vault_id: &plain.base.sync.vault_id, version: plain.version() });
    crate::vault::note_escrow_read(sources.db, &address, told).await;

    let wrote = match &seen.wrote {
        Some(bytes) => escrow::open_any(&rk, bytes.clone()).await.ok().map(|plain| (escrow::sha256_hex(bytes), plain)),
        None => None,
    };
    let db = sources.db;
    match (wrote.or(read), &seen.head) {
        (Some((sha256, plain)), _) => {
            crate::vault::note_escrow_standing(db, &address, &sha256, Some(&plain.base.sync.vault_id)).await
        }
        (None, Some(Some(etag))) => {
            crate::vault::note_escrow_standing(db, &address, etag.trim().trim_matches('"'), None).await
        }
        _ => {}
    }
}
