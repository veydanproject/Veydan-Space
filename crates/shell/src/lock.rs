// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The lock of the app, as the shell runs it: the [`Lock`] is in place
//! before any module is set up, its commands are the shell's, its events
//! reach the UI as Tauri events, and the auto-lock ticks here.

use serde::Serialize;
use std::time::Duration;
use tauri::{Emitter, Manager};
use tokio::sync::broadcast::{error::RecvError, Receiver};
use veydan_core::{settings, AppError, CmdResult, Core, Schema};
use veydan_lock::{Event, KeyUser, Lock, LockStatus};

/// The tables of the lock in the data file, under the module name `lock`.
pub(crate) const SCHEMA: Schema = Schema {
    module: "lock",
    steps: veydan_lock::SCHEMA_STEPS,
};

/// Minutes of inactivity before the lock closes: a setting of the core. The
/// name is older than the lock of the whole app; the key is synced, and
/// synced keys are part of the frozen vault format.
pub const TIMEOUT_KEY: &str = "notes_lock_timeout_min";
/// How often the auto-lock looks at the session.
const TICK: Duration = Duration::from_secs(10);

pub const EVENT_LOCKED: &str = "lock://locked";
pub const EVENT_UNLOCKED: &str = "lock://unlocked";
/// The key row or what is under the key changed: the passwords reload.
pub const EVENT_VAULT_CHANGED: &str = "passwords://vault-changed";

/// The event of the UI for an event of the lock. A reset changes what is
/// under the key as well.
fn event_name(event: Event) -> &'static str {
    match event {
        Event::Locked => EVENT_LOCKED,
        Event::Unlocked => EVENT_UNLOCKED,
        Event::Changed | Event::Reset => EVENT_VAULT_CHANGED,
    }
}

fn timeout_of(value: Option<&str>) -> u32 {
    value
        .and_then(|v| v.parse().ok())
        .unwrap_or(veydan_lock::DEFAULT_TIMEOUT_MIN)
}

/// Put the lock of the data file in place, knowing what the modules keep
/// under its key: take over what an earlier build kept elsewhere, open the
/// vault without a lock, follow the timeout setting, pass the events on to
/// the UI and start the auto-lock. Runs once `Core` is managed and before
/// the setups of the modules, inside the setup of the app: the lock is
/// managed open, before the first command is served, on every platform.
pub(crate) fn start(app: &tauri::App, key_users: Vec<KeyUser>) {
    let core = app.state::<Core>();
    let lock = Lock::with_key_users(core.db.clone(), key_users);
    // Subscribed first: what the opening tells reaches the UI too.
    let events = lock.subscribe();
    tauri::async_runtime::block_on(prepare(&lock));
    let timeout = tauri::async_runtime::block_on(settings::get(&core.db, TIMEOUT_KEY));
    lock.set_timeout(timeout_of(timeout.as_deref()));
    let handle = app.handle().clone();
    core.settings.subscribe(TIMEOUT_KEY, move |value| {
        let app = handle.clone();
        Box::pin(async move {
            if let Some(lock) = app.try_state::<Lock>() {
                lock.set_timeout(timeout_of(value.as_deref()));
            }
        })
    });
    forward_events(app.handle().clone(), events);
    app.manage(lock);
    auto_lock(app.handle().clone());
}

/// Take over what an earlier build kept elsewhere and, without a PIN, open
/// the vault with the built-in secret. Awaited before the lock is managed:
/// opened in the background, a command right after the start (the first
/// identity of the messenger, a password) met a vault that was still
/// closed (`vault_locked`; 19, № 54). The page waits for it: its window is
/// built once the setup of the app is done (`app::open_windows`).
async fn prepare(lock: &Lock) {
    // On failure the lock stays closed for this run, and the next start tries again.
    if let Err(e) = lock.upgrade().await {
        eprintln!("lock: what an earlier build kept was not taken over: {e}");
    }
    if let Err(e) = lock.open_default().await {
        eprintln!("lock: {e}");
    }
}

fn forward_events(app: tauri::AppHandle, mut events: Receiver<Event>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let _ = app.emit(event_name(event), ());
                }
                // Events were lost: the UI hears where the lock is now.
                Err(RecvError::Lagged(_)) => {
                    let Some(lock) = app.try_state::<Lock>() else {
                        continue;
                    };
                    for name in caught_up(lock.is_locked().await) {
                        let _ = app.emit(name, ());
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// What the UI hears after events were lost: the state of the session, and
/// that the key may have changed.
fn caught_up(locked: bool) -> [&'static str; 2] {
    let session = if locked { EVENT_LOCKED } else { EVENT_UNLOCKED };
    [session, EVENT_VAULT_CHANGED]
}

/// The session closes once the timeout passes.
fn auto_lock(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let lock = app.state::<Lock>();
        loop {
            tokio::time::sleep(TICK).await;
            lock.tick();
        }
    });
}

/// Status plus the recovery key when one was just created. The key is shown once.
#[derive(Debug, Serialize)]
pub struct LockSetResult {
    #[serde(flatten)]
    pub status: LockStatus,
    pub recovery_key: Option<String>,
}

#[tauri::command]
pub async fn lock_status(lock: tauri::State<'_, Lock>) -> CmdResult<LockStatus> {
    Ok(lock.status().await)
}

/// Enable, change or (with `password = None`) remove the lock.
/// `current` is required whenever a secret is already set.
/// The first enable also creates the recovery key and returns it once —
/// unless the recovery is held by the Recovery Key of the account
/// (`recovery_held` of the status): then no words are made, here or at any
/// later change.
#[tauri::command]
pub async fn lock_set(
    password: Option<String>,
    current: Option<String>,
    kind: Option<String>,
    hint: Option<String>,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<LockSetResult> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let recovery_key = lock.set(password, current, kind, hint).await?;
        Ok(LockSetResult {
            status: lock.status().await,
            recovery_key,
        })
    })
    .await
}

/// Replace the recovery key. The old one stops working. Refused with
/// `recovery_held` while the recovery is held by the Recovery Key of the
/// account: its words are issued anew by the module `cloud` alone.
#[tauri::command]
pub async fn lock_recovery_regenerate(
    current: String,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<String> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        Ok(lock.recovery_regenerate(&current).await?)
    })
    .await
}

/// Step 1 of recovery: confirm the code opens the vault, nothing changes.
#[tauri::command]
pub async fn lock_recovery_check(code: String, lock: tauri::State<'_, Lock>) -> CmdResult<()> {
    Ok(lock.recovery_check(&code).await?)
}

/// Step 2 of recovery: set a new secret with the code, unlock, and hand out
/// a fresh recovery key. The used code stops working. Where the recovery
/// of the lock is held by the Recovery Key of the account (`recovery_held`
/// of the status) no key is made — `recovery_key` is null and the code
/// keeps working: the account has one set of words, the Cloud's.
#[tauri::command]
pub async fn lock_recover(
    code: String,
    password: String,
    kind: Option<String>,
    hint: Option<String>,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<LockSetResult> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let recovery_key = lock.recover(&code, password, kind, hint).await?;
        Ok(LockSetResult {
            status: lock.status().await,
            recovery_key,
        })
    })
    .await
}

/// Step 2 of recovery for a lock whose second wrap is the Recovery Key of
/// 12 words (platform-spec 8.1, cloud-recovery.md §5): set a new secret
/// with the words and unlock. The words stay valid: nothing is handed out.
#[tauri::command]
pub async fn lock_recover_keep(
    words: String,
    password: String,
    kind: Option<String>,
    hint: Option<String>,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<LockStatus> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        lock.recover_keep(&words, password, kind, hint).await?;
        Ok(lock.status().await)
    })
    .await
}

/// Refused (`vault_locked`) while the lock of the app is closed: a command
/// that reads out what the lock guards (an export) asks this itself, as
/// the screen of an update the network asks for stands in place of the
/// lock's gate. Nothing refused where no lock is in place.
pub async fn unlocked<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> CmdResult<()> {
    match app.try_state::<Lock>() {
        Some(lock) if lock.is_locked().await => Err(AppError::VaultLocked),
        _ => Ok(()),
    }
}

/// Only behind an open lock: `0` turns the auto-lock off, on every device
/// the setting reaches.
#[tauri::command]
pub async fn lock_timeout_set(
    minutes: u32,
    core: tauri::State<'_, Core>,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<LockStatus> {
    if lock.is_locked().await {
        return Err(AppError::VaultLocked);
    }
    core.settings
        .set(TIMEOUT_KEY, &minutes.to_string())
        .await?;
    lock.set_timeout(minutes);
    Ok(lock.status().await)
}

/// A wrong secret is `other` («Wrong password»). After three in a row,
/// counted in the data file, the next one is not looked at before its wait
/// is over: `lock_wait`, the seconds left as its message.
#[tauri::command]
pub async fn lock_unlock(password: String, lock: tauri::State<'_, Lock>) -> CmdResult<LockStatus> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        lock.unlock(&password).await?;
        Ok(lock.status().await)
    })
    .await
}

#[tauri::command]
pub async fn lock_lock(lock: tauri::State<'_, Lock>) -> CmdResult<LockStatus> {
    lock.lock();
    Ok(lock.status().await)
}

/// Frontend reports user activity so the inactivity timer restarts.
#[tauri::command]
pub async fn lock_touch(lock: tauri::State<'_, Lock>) -> CmdResult<()> {
    lock.touch();
    Ok(())
}

/// How many vault keys that a synced row replaced are still closed: what this
/// device encrypted with them cannot be read until their secret is given.
#[tauri::command]
pub async fn vault_replaced_keys(lock: tauri::State<'_, Lock>) -> CmdResult<usize> {
    Ok(lock.closed_keys().await?)
}

/// Open the replaced keys with what this device had before the synced row
/// came: the PIN or password, or the recovery key of that row — the code of
/// 24 characters or the 12 words, whichever it was made with. Returns how
/// many stay closed. A secret that opens none is `other` («Wrong password»)
/// and is counted in the data file, apart from the wrong secrets of the
/// lock: after the third the next one is answered `lock_wait` with the
/// seconds left, unlooked at, and no unlock forgives the count (pq-plan
/// §11, rows 108, 113).
#[tauri::command]
pub async fn vault_replaced_keys_open(
    secret: String,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<usize> {
    Ok(lock.open_replaced_keys(secret.trim()).await?)
}

/// Give up the replaced keys nobody can open, and with them what only they
/// read on this device (`Lock::give_up_unread`): the way out when the
/// earlier PIN is forgotten and no recovery key is at hand. `confirm` is
/// the word the person typed, `veydan_lock::GIVE_UP_WORD` («DELETE»); any
/// other is refused (`other`, `veydan_lock::ERR_NOT_CONFIRMED`), as is the
/// call while nothing waits (`other`, `veydan_lock::ERR_NOTHING_WAITS`) and
/// behind a closed lock (`vault_locked`).
///
/// `secret` is the PIN or password of the lock, asked for where the device
/// has one and checked as a reset checks it: missing or wrong is `other`
/// with `veydan_lock::ERR_WRONG`, a wrong one is counted with those of the
/// unlock, and after too many the answer is `lock_wait` with the seconds.
/// Without a lock it is left out. Nothing is given up that the secret
/// reads: the key of the vault and every replaced key are tried with it
/// first, and what opens is moved, not removed (the call then succeeds,
/// also when nothing was left to give up). A vault written by a newer app
/// is refused untouched with `vault_unsupported`: the way on is to update
/// the app. An error of the data file or of the key derivation means
/// nothing was removed; the call is made again.
///
/// `recovery_unused` (`recoveryUnused`, left out: false) is the person's
/// word that the recovery key of the vault is not to be had. It is asked
/// for only in a mismatch — the lock does not open the key of the vault —
/// while the vault has a recovery key (`LockStatus.has_recovery`): what
/// goes then may be under the key of the vault, the messenger's key among
/// it, and the recovery key would read it. Without the word the answer is
/// `recovery_unused`, nothing removed: the screen offers the recovery key
/// first and says what goes.
///
/// Returns the status after it. `secrets_unread` is false unless the lock
/// does not open the key of the vault and a replaced key the secret opens
/// stays with what it reads: a reset of the vault then carries that to
/// its new key. Then a reset of the vault and the removal of the
/// messenger's identity go through (pq-plan §11, rows 108, 131).
#[tauri::command]
pub async fn vault_replaced_keys_give_up(
    confirm: String,
    secret: Option<String>,
    recovery_unused: Option<bool>,
    lock: tauri::State<'_, Lock>,
) -> CmdResult<LockStatus> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        lock.give_up_unread(
            &confirm,
            secret.as_deref(),
            recovery_unused.unwrap_or(false),
        )
        .await?;
        Ok(lock.status().await)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ui_hears_the_lock_under_the_names_of_section_8() {
        assert_eq!(event_name(Event::Locked), "lock://locked");
        assert_eq!(event_name(Event::Unlocked), "lock://unlocked");
        assert_eq!(event_name(Event::Changed), "passwords://vault-changed");
        assert_eq!(event_name(Event::Reset), "passwords://vault-changed");
    }

    #[test]
    fn after_lost_events_the_ui_hears_the_state_of_the_lock() {
        assert_eq!(
            caught_up(true),
            ["lock://locked", "passwords://vault-changed"]
        );
        assert_eq!(
            caught_up(false),
            ["lock://unlocked", "passwords://vault-changed"]
        );
    }

    /// The lock of a new data file comes out of `prepare` open: the box of
    /// the messenger takes an identity at once. Without it the vault stays
    /// closed until a background task gets to it.
    #[tokio::test]
    async fn the_vault_of_a_new_data_file_is_open_once_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let db = veydan_core::db::open(
            &dir.path().join(veydan_core::db::DB_FILE),
            &[veydan_core::SCHEMA, SCHEMA],
        )
        .await
        .unwrap();
        let unprepared = Lock::with_key_users(db.clone(), Vec::new());
        assert!(!unprepared.secret_box("messenger").is_unlocked());
        assert!(unprepared
            .secret_box("messenger")
            .put("identity", b"nsec")
            .await
            .is_err());

        let lock = Lock::with_key_users(db.clone(), Vec::new());
        prepare(&lock).await;
        assert!(lock.secret_box("messenger").is_unlocked());
        lock.secret_box("messenger")
            .put("identity", b"nsec")
            .await
            .unwrap();
        assert!(!lock.is_locked().await);
        db.close().await;
    }

    /// What a page could reach without the lock screen (the export under a
    /// block of an update) asks the lock itself: refused while it is shut.
    #[tokio::test]
    async fn a_command_behind_the_lock_is_refused_while_it_is_shut() {
        use tauri::Manager;
        let dir = tempfile::tempdir().unwrap();
        let db = data_file(&dir.path().join("a.db")).await;
        let app = tauri::test::mock_app();
        assert!(unlocked(app.handle()).await.is_ok(), "no lock, no guard");
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("2468".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.lock();
        app.manage(lock);
        assert!(matches!(
            unlocked(app.handle()).await,
            Err(AppError::VaultLocked)
        ));
        assert!(app.state::<Lock>().unlock("2468").await.unwrap());
        assert!(unlocked(app.handle()).await.is_ok());
        app.state::<Lock>().lock();
        assert!(unlocked(app.handle()).await.is_err());
        db.close().await;
    }

    async fn data_file(path: &std::path::Path) -> sqlx::Pool<sqlx::Sqlite> {
        veydan_core::db::open(path, &[veydan_core::SCHEMA, SCHEMA])
            .await
            .unwrap()
    }

    /// A wall clock the test moves, for the limit of wrong secrets.
    fn clock(
        start: u64,
    ) -> (
        std::sync::Arc<std::sync::atomic::AtomicU64>,
        veydan_lock::Clock,
    ) {
        let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(start));
        let shown = now.clone();
        (
            now,
            std::sync::Arc::new(move || shown.load(std::sync::atomic::Ordering::SeqCst)),
        )
    }

    /// A device whose lock (the PIN `4821`, with its Recovery Key) gave
    /// way, while the app was closed, to the row of another device behind
    /// the PIN `2468`, as sync does it: the old wrap is kept, and the
    /// value the messenger put under the old key waits for it. Returns the
    /// lock, closed, and the 12 words of the replaced row.
    async fn replaced_while_closed(
        dir: &std::path::Path,
        time: veydan_lock::Clock,
    ) -> (Lock, String) {
        let db = data_file(&dir.join("a.db")).await;
        let lock = Lock::new(db.clone()).with_clock(time);
        lock.open_default().await.unwrap();
        let words = lock
            .set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("the first lock hands out its recovery key");
        lock.secret_box("messenger")
            .put("identity.pq", b"the secret")
            .await
            .unwrap();

        let other = data_file(&dir.join("b.db")).await;
        let b = Lock::new(other.clone());
        b.open_default().await.unwrap();
        b.set(Some("2468".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let theirs = veydan_lock::key_id(&other).await.unwrap().unwrap();
        other.close().await;
        lock.lock();
        lock.keep_replaced_key(Some(&theirs)).await.unwrap();
        let mut conn = db.acquire().await.unwrap();
        let b_path = dir.join("b.db").display().to_string();
        for (sql, path) in [
            ("ATTACH DATABASE ? AS b", Some(b_path)),
            ("DELETE FROM main.password_vault", None),
            (
                "INSERT INTO main.password_vault SELECT * FROM b.password_vault",
                None,
            ),
            ("DETACH DATABASE b", None),
        ] {
            let query = sqlx::query(sql);
            let query = match path {
                Some(path) => query.bind(path),
                None => query,
            };
            query.execute(&mut *conn).await.unwrap();
        }
        drop(conn);
        lock.refresh_after_sync().await;
        (lock, words)
    }

    fn code_of(error: &AppError) -> serde_json::Value {
        serde_json::to_value(error).unwrap()
    }

    /// Pq-plan §11, row 113, through the commands of the screens: wrong
    /// PINs of `lock_unlock` and wrong earlier PINs of
    /// `vault_replaced_keys_open` are counted apart, in the data file; the
    /// fourth secret of either is answered `lock_wait` with the seconds
    /// left — the right one too — and an unlock forgives nothing of the
    /// guesses at the earlier PIN. The clock is the test's: nothing waits.
    #[tokio::test]
    async fn wrong_secrets_are_answered_lock_wait_by_the_commands() {
        use std::sync::atomic::Ordering;
        use tauri::Manager;
        let dir = tempfile::tempdir().unwrap();
        let (now, time) = clock(1_000);
        let (lock, _words) = replaced_while_closed(dir.path(), time).await;
        let app = tauri::test::mock_app();
        app.manage(lock);

        // The lock: three wrong PINs, then nothing is looked at for a second.
        for _ in 0..3 {
            let wrong = lock_unlock("0000".into(), app.state()).await.unwrap_err();
            assert_eq!(code_of(&wrong)["message"], veydan_lock::ERR_WRONG);
        }
        let wait = lock_unlock("2468".into(), app.state()).await.unwrap_err();
        assert_eq!(
            code_of(&wait),
            serde_json::json!({ "code": "lock_wait", "message": "1" })
        );
        assert!(lock_status(app.state()).await.unwrap().locked);
        now.store(1_001, Ordering::SeqCst);
        let status = lock_unlock("2468".into(), app.state()).await.unwrap();
        assert!(!status.locked);
        assert!(
            status.secrets_unread,
            "a value waits under the replaced key"
        );
        assert_eq!(vault_replaced_keys(app.state()).await.unwrap(), 1);

        // The earlier PIN: its own count, which the unlock above and the
        // one below do not forgive.
        for _ in 0..3 {
            let wrong = vault_replaced_keys_open("0000".into(), app.state())
                .await
                .unwrap_err();
            assert_eq!(code_of(&wrong)["message"], veydan_lock::ERR_WRONG);
        }
        lock_lock(app.state()).await.unwrap();
        assert!(
            !lock_unlock("2468".into(), app.state())
                .await
                .unwrap()
                .locked
        );
        let wait = vault_replaced_keys_open("4821".into(), app.state())
            .await
            .unwrap_err();
        assert_eq!(
            code_of(&wait),
            serde_json::json!({ "code": "lock_wait", "message": "1" })
        );
        assert_eq!(vault_replaced_keys(app.state()).await.unwrap(), 1);
        now.store(1_002, Ordering::SeqCst);
        assert_eq!(
            vault_replaced_keys_open(" 4821 ".into(), app.state())
                .await
                .unwrap(),
            0
        );
        assert!(!lock_status(app.state()).await.unwrap().secrets_unread);
    }

    /// The word of a reset of the post-quantum secret refused by the store
    /// (`seams::pq_code::reset_store`), from the very failure of the box
    /// the messenger reads its secret through (`SecretBox::read`, whose
    /// text its store keeps as `Storage`): the secret waits under the
    /// replaced key for the PIN this device had — `pq_reset_store_pin`.
    /// Once that PIN has opened the key the value reads; a failure of the
    /// database and a key that changed while the value was read have no
    /// word (the page words them as any other failure).
    #[tokio::test]
    async fn a_value_under_a_replaced_key_that_waits_refuses_a_reset_with_its_word() {
        use crate::seams::pq_code;
        let dir = tempfile::tempdir().unwrap();
        let (_now, time) = clock(1_000);
        let (lock, _words) = replaced_while_closed(dir.path(), time).await;
        assert!(lock.unlock("2468").await.unwrap());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        let failure = match lock.secret_box("messenger").read("identity.pq").await {
            Err(veydan_lock::BoxFailure::Store(m)) => m,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            pq_code::reset_store(&failure),
            Some(pq_code::RESET_STORE_PIN)
        );
        assert_eq!(pq_code::RESET_STORE_PIN, "pq_reset_store_pin");

        assert_eq!(lock.open_replaced_keys("4821").await.unwrap(), 0);
        assert!(lock
            .secret_box("messenger")
            .read("identity.pq")
            .await
            .unwrap()
            .is_some());
        let veydan_lock::BoxFailure::Store(db) =
            veydan_lock::BoxFailure::of(veydan_lock::Error::Db("disk I/O error".into()))
        else {
            panic!("a failure of the database is one of the store");
        };
        assert_eq!(pq_code::reset_store(&db), None);
        assert_eq!(
            pq_code::reset_store(
                "the key of the vault or its replaced keys changed while the value was read"
            ),
            None
        );
    }

    /// Review of pq/lock-rescue, B1 (c) and (b), through the commands the
    /// screen of the earlier PIN will call. The replaced key opens with
    /// the recovery key of its row as well as with its PIN; a recovery key
    /// of nothing is a wrong secret. And when the person has neither, the
    /// word gives the key up: after it nothing is unread, and there is
    /// nothing more to give up.
    #[tokio::test]
    async fn the_replaced_keys_open_with_their_recovery_key_or_are_given_up_on_the_word() {
        use tauri::Manager;
        let message_of = |e: AppError| code_of(&e)["message"].clone();

        // The 12 words of the replaced row.
        let dir = tempfile::tempdir().unwrap();
        let (_now, time) = clock(1_000);
        let (lock, words) = replaced_while_closed(dir.path(), time).await;
        let app = tauri::test::mock_app();
        app.manage(lock);
        assert!(
            !lock_unlock("2468".into(), app.state())
                .await
                .unwrap()
                .locked
        );
        assert_eq!(vault_replaced_keys(app.state()).await.unwrap(), 1);
        let wrong = vault_replaced_keys_open(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
                .into(),
            app.state(),
        )
        .await
        .unwrap_err();
        assert_eq!(message_of(wrong), veydan_lock::ERR_WRONG);
        assert_eq!(
            vault_replaced_keys_open(format!("  {}\n", words.to_uppercase()), app.state())
                .await
                .unwrap(),
            0
        );
        let status = lock_status(app.state()).await.unwrap();
        assert!(!status.secrets_unread);
        assert_eq!(
            app.state::<Lock>()
                .secret_box("messenger")
                .read("identity.pq")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the secret"
        );
        let give_up = |confirm: &str, secret: Option<&str>| {
            vault_replaced_keys_give_up(confirm.into(), secret.map(Into::into), None, app.state())
        };
        let nothing = give_up(veydan_lock::GIVE_UP_WORD, Some("2468"))
            .await
            .unwrap_err();
        assert_eq!(message_of(nothing), veydan_lock::ERR_NOTHING_WAITS);

        // Neither the PIN nor the words: the key is given up.
        let dir = tempfile::tempdir().unwrap();
        let (_now, time) = clock(1_000);
        let (lock, _words) = replaced_while_closed(dir.path(), time).await;
        let app = tauri::test::mock_app();
        app.manage(lock);
        let give_up = |confirm: &str, secret: Option<&str>| {
            vault_replaced_keys_give_up(confirm.into(), secret.map(Into::into), None, app.state())
        };
        let closed = give_up(veydan_lock::GIVE_UP_WORD, Some("2468"))
            .await
            .unwrap_err();
        assert_eq!(code_of(&closed)["code"], "vault_locked");
        assert!(
            lock_unlock("2468".into(), app.state())
                .await
                .unwrap()
                .secrets_unread
        );
        let unconfirmed = give_up("yes", Some("2468")).await.unwrap_err();
        assert_eq!(message_of(unconfirmed), veydan_lock::ERR_NOT_CONFIRMED);
        // Review round 3, m1: the lock is on — its secret is asked for.
        for secret in [None, Some("0000")] {
            let refused = give_up(veydan_lock::GIVE_UP_WORD, secret)
                .await
                .unwrap_err();
            assert_eq!(message_of(refused), veydan_lock::ERR_WRONG);
        }
        assert_eq!(vault_replaced_keys(app.state()).await.unwrap(), 1);
        let status = give_up(veydan_lock::GIVE_UP_WORD, Some("2468"))
            .await
            .unwrap();
        assert!(!status.secrets_unread && !status.locked);
        assert_eq!(vault_replaced_keys(app.state()).await.unwrap(), 0);
        assert!(app
            .state::<Lock>()
            .secret_box("messenger")
            .read("identity.pq")
            .await
            .unwrap()
            .is_none());
    }

    /// Review of pq/lock-rescue, round 4 (m1, m5), through the commands:
    /// in a mismatch of a vault that has a recovery key, giving up answers
    /// `recovery_unused` and removes nothing until the person says the
    /// recovery key is not to be had; and a vault a newer app wrote is
    /// told by the status (`unsupported`) and refused with
    /// `vault_unsupported`.
    #[tokio::test]
    async fn giving_up_asks_for_the_recovery_key_first_and_refuses_a_newer_vault() {
        use tauri::Manager;
        let dir = tempfile::tempdir().unwrap();
        let db = data_file(&dir.path().join("a.db")).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("2468".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("identity.nsec", b"the key")
            .await
            .unwrap();
        // Another wrap of the row: the PIN passes the check of the lock
        // and does not open it. Sixteen bytes of salt, in base64.
        sqlx::query("UPDATE password_vault SET kdf_salt = 'BwcHBwcHBwcHBwcHBwcHBw=='")
            .execute(&db)
            .await
            .unwrap();
        lock.lock();
        let app = tauri::test::mock_app();
        app.manage(lock);
        let status = lock_unlock("2468".into(), app.state()).await.unwrap();
        assert_eq!(status.vault, "mismatch");
        assert!(status.has_recovery && !status.unsupported);
        let give_up = |recovery_unused: Option<bool>| {
            vault_replaced_keys_give_up(
                veydan_lock::GIVE_UP_WORD.into(),
                Some("2468".into()),
                recovery_unused,
                app.state(),
            )
        };
        for unsaid in [None, Some(false)] {
            let refused = give_up(unsaid).await.unwrap_err();
            assert_eq!(code_of(&refused)["code"], "recovery_unused");
        }
        let stored = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM lock_secrets")
                .fetch_one(&db)
                .await
                .unwrap()
        };
        assert_eq!(stored().await, 1);

        // A newer app's row: told before anything is tried.
        sqlx::query("UPDATE password_vault SET crypto_version = 2")
            .execute(&db)
            .await
            .unwrap();
        assert!(lock_status(app.state()).await.unwrap().unsupported);
        let newer = give_up(Some(true)).await.unwrap_err();
        assert_eq!(code_of(&newer)["code"], "vault_unsupported");
        assert_eq!(stored().await, 1);
        sqlx::query("UPDATE password_vault SET crypto_version = 1")
            .execute(&db)
            .await
            .unwrap();

        let status = give_up(Some(true)).await.unwrap();
        assert!(!status.secrets_unread);
        assert_eq!(stored().await, 0);
    }

    #[test]
    fn a_timeout_that_does_not_parse_is_the_default() {
        assert_eq!(timeout_of(Some("15")), 15);
        assert_eq!(timeout_of(Some("0")), 0);
        assert_eq!(timeout_of(Some("soon")), veydan_lock::DEFAULT_TIMEOUT_MIN);
        assert_eq!(timeout_of(None), veydan_lock::DEFAULT_TIMEOUT_MIN);
    }

    /// The auto-lock is not switched off behind a closed lock.
    #[tokio::test]
    async fn the_timeout_changes_only_behind_an_open_lock() {
        use tauri::Manager;
        let dir = tempfile::tempdir().unwrap();
        let db = veydan_core::db::open(
            &dir.path().join(veydan_core::db::DB_FILE),
            &[veydan_core::SCHEMA, SCHEMA],
        )
        .await
        .unwrap();
        let app = tauri::test::mock_app();
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        app.manage(lock);
        app.manage(Core::new(
            db,
            dir.path().to_owned(),
            veydan_core::Directory::default(),
        ));

        lock_timeout_set(15, app.state(), app.state())
            .await
            .unwrap();
        app.state::<Lock>().lock();
        assert!(matches!(
            lock_timeout_set(0, app.state(), app.state()).await,
            Err(AppError::VaultLocked)
        ));
        assert_eq!(app.state::<Lock>().timeout(), 15);
        let core = app.state::<Core>();
        assert_eq!(core.settings.get(TIMEOUT_KEY).await.as_deref(), Some("15"));
    }

    /// The fork of words (platform-spec 8.1, `recovery_holder`), through
    /// the commands the screens of the lock call: while the recovery is
    /// held by the Recovery Key of the account, `lock_set` hands out no
    /// words at the first PIN nor at a change of it, the button of the
    /// settings (`lock_recovery_regenerate`) is answered `recovery_held`
    /// with or without a second wrap. A lock nobody holds gets its 12
    /// words.
    #[tokio::test]
    async fn a_held_lock_hands_out_no_words_through_the_commands() {
        use tauri::Manager;
        let dir = tempfile::tempdir().unwrap();
        let db = data_file(&dir.path().join("held.db")).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        // What the module `cloud` says of an account that has its words.
        assert!(lock.recovery_hold().await.unwrap());
        let app = tauri::test::mock_app();
        app.manage(lock);

        let set = lock_set(Some("2468".into()), None, Some("pin".into()), None, app.state())
            .await
            .unwrap();
        assert_eq!(set.recovery_key, None);
        assert!(set.status.enabled && set.status.recovery_held && !set.status.has_recovery);
        let json = serde_json::to_value(&set).unwrap();
        assert_eq!((&json["recovery_held"], &json["recovery_key"]), (&serde_json::json!(true), &serde_json::Value::Null));
        let refused = lock_recovery_regenerate("2468".into(), app.state()).await.unwrap_err();
        assert_eq!(code_of(&refused), serde_json::json!({ "code": "recovery_held" }));
        let changed = lock_set(Some("1357".into()), Some("2468".into()), Some("pin".into()), None, app.state())
            .await
            .unwrap();
        assert_eq!(changed.recovery_key, None);
        assert!(!lock_status(app.state()).await.unwrap().has_recovery);

        // The key of the account is wrapped around the row by the module
        // `cloud`; its words go by `lock_recover_keep`, never by the path
        // that would make words of the lock.
        let rk = *b"0123456789abcdef";
        assert!(app.state::<Lock>().recovery_restore_v2(&rk).await.unwrap());
        let status = lock_status(app.state()).await.unwrap();
        assert!(status.has_recovery && status.recovery_held);
        let refused = lock_recovery_regenerate("1357".into(), app.state()).await.unwrap_err();
        assert_eq!(code_of(&refused), serde_json::json!({ "code": "recovery_held" }));
        db.close().await;

        // Nobody holds the recovery (a product without the cloud, or an
        // account without its words): the first PIN shows 12 words.
        let db = data_file(&dir.path().join("own.db")).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let app = tauri::test::mock_app();
        app.manage(lock);
        let set = lock_set(Some("2468".into()), None, Some("pin".into()), None, app.state())
            .await
            .unwrap();
        assert_eq!(set.recovery_key.expect("the words of the lock").split(' ').count(), 12);
        assert!(set.status.has_recovery && !set.status.recovery_held);
        db.close().await;
    }
}
