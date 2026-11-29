// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The file locks of the data folder off the screen of an iPhone
//! (`MediaService::follow_the_app`, `sqlite_gate`): a binary of its own,
//! since the gate is a state of the process.

use async_trait::async_trait;
use messenger_core::{Result, SecretStore};
use messenger_media::{runs, MediaService};
use messenger_store::Store;
use std::fs::{File, TryLockError};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

struct NoSecrets;

#[async_trait]
impl SecretStore for NoSecrets {
    async fn get(&self, _key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(None)
    }
    async fn put(&self, _key: &str, _value: &[u8]) -> Result<()> {
        Ok(())
    }
    async fn delete(&self, _key: &str) -> Result<()> {
        Ok(())
    }
    async fn is_unlocked(&self) -> bool {
        true
    }
}

#[derive(Clone, Default)]
struct Tasks {
    begun: Arc<AtomicUsize>,
    ended: Arc<AtomicUsize>,
}

impl sqlite_gate::Keeper for Tasks {
    fn begin(&self) -> Option<usize> {
        Some(self.begun.fetch_add(1, Ordering::SeqCst) + 1)
    }
    fn end(&self, _task: usize) {
        self.ended.fetch_add(1, Ordering::SeqCst);
    }
}

/// Whether some process (this one, through another open file) holds a lock
/// on `path`: the exclusive lock is refused then.
fn locked(path: &Path) -> bool {
    let file = File::open(path).unwrap();
    match file.try_lock() {
        Ok(()) => {
            file.unlock().unwrap();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => panic!("{e}"),
    }
}

/// Waits for `ok`. The bound is no oracle, only so a broken service fails
/// the test instead of hanging it: a busy host may take its time.
async fn until(what: &str, ok: impl Fn() -> bool) {
    let wait = async {
        while !ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(60), wait)
        .await
        .is_err()
    {
        panic!("{what}: never happened");
    }
}

/// Waits until the gate has watched for longer than its QUIET (`looks`).
async fn past_quiet() {
    let from = sqlite_gate::looks();
    let enough = (sqlite_gate::QUIET.as_millis() / sqlite_gate::TICK.as_millis()) as usize + 2;
    until("the gate watched past QUIET", || {
        sqlite_gate::looks() >= from + enough
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_of_the_folder_is_let_go_before_the_app_is_frozen_and_a_run_keeps_it_awake() {
    let tasks = Tasks::default();
    assert!(sqlite_gate::enable(tasks.clone(), |job| {
        tokio::spawn(job);
    }));
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().await.unwrap();
    let svc = MediaService::new(store, Arc::new(NoSecrets), dir.path()).unwrap();
    svc.recover().await.unwrap();
    let folder = svc.cache_dir().join("transfers.lock");
    assert!(
        locked(&folder),
        "the service holds the folder on the screen"
    );

    // A run under way keeps the app awake and the folder held.
    let run = runs::take(svc.cache_dir(), "t1")
        .await
        .unwrap()
        .expect("file locks here");
    sqlite_gate::background();
    past_quiet().await;
    assert_eq!(
        tasks.ended.load(Ordering::SeqCst),
        0,
        "the task is held while the run lives"
    );
    assert!(
        locked(&folder),
        "the folder is held while the app stays awake"
    );

    // The run ends: the folder is let go before the task ends.
    drop(run);
    until("the task ended", || tasks.ended.load(Ordering::SeqCst) == 1).await;
    assert!(
        !locked(&folder),
        "nothing is locked when the app may be frozen"
    );

    // Back on the screen the folder is held again.
    sqlite_gate::foreground();
    until("the folder held again", || locked(&folder)).await;
    assert!(!svc.take_stopped_away(), "no transfer was stopped");

    // A service released for good takes the folder no more.
    svc.release();
    sqlite_gate::background();
    sqlite_gate::foreground();
    // Back decides on the thread that tells it: a released service starts no
    // take of the folder, so there is nothing to wait for.
    assert!(!locked(&folder), "a released service holds nothing");
}
