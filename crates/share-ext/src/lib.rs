// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The messenger inside the share extension of the iPhone («Поделиться»
//! into Veydan from another app, internal/messenger-wire.md §5). The
//! extension is a process of its own with no page and no Tauri: it gets
//! what the user shares, shows the chats and sends by itself, the app
//! closed or not. For that it opens the same data file the app keeps in
//! the container of the app group (`crates/shell/src/ios_group.rs`), opens
//! the lock of the app with its default secret or the PIN the user types,
//! takes the messenger's key from the lock's secret box as the app does
//! (`HostSecretStore` of messenger-app) and starts the runtime without the
//! engine of calls. The C functions (`include/veydan_share.h`) are what the
//! Swift of the extension calls; one session at a time.
//!
//! The app and the extension write one SQLite file: SQLite's lock keeps
//! them apart, and the app reads the messages the extension wrote when it
//! comes back to the front (its chat reloads on visibility).

use messenger_core::{MessengerConfig, SecretStore, TextFormat};
use messenger_runtime::MessengerRuntime;
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use veydan_lock::Lock;
use zeroize::Zeroizing;

/// What `veydan_share_open` answers (`veydan_share.h`).
pub const OK: i32 = 0;
pub const LOCKED: i32 = 1;
pub const NO_IDENTITY: i32 = 2;
pub const ERROR: i32 = 3;
/// The lock tries no secret for now, after wrong ones in a row
/// (`veydan_lock::Error::Wait`): `veydan_share_error` is the number of
/// seconds left, in digits. The secret given was not looked at, right or
/// wrong.
pub const WAIT: i32 = 4;

/// The stages of a send (`veydan_share.h`).
pub const STAGE_PREPARING: i32 = 1;
pub const STAGE_UPLOADING: i32 = 2;
pub const STAGE_SENDING: i32 = 3;
pub const STAGE_DONE: i32 = 4;

/// The data file of the app under its data folder (`veydan_core::db::DB_FILE`).
const DB_FILE: &str = "app.db";
/// The messenger's folder under the data folder (`DATA_SUBDIR` of messenger-app).
const MESSENGER_SUBDIR: &str = "messenger";
/// The secret box of the lock the messenger keeps its key in (`SECRET_BOX` of messenger-app).
const SECRET_BOX: &str = "messenger";
/// The longest a send waits for its files to go up and its messages to go out.
const SEND_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often the send looks at its transfers and messages.
const POLL: Duration = Duration::from_millis(400);

struct Session {
    rt: tokio::runtime::Runtime,
    #[allow(dead_code)]
    lock: Arc<Lock>,
    messenger: Arc<MessengerRuntime>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn fail(e: impl std::fmt::Display) -> i32 {
    *LAST_ERROR.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.to_string());
    ERROR
}

/// The messenger's key, read from the lock's secret box as the app reads it.
struct LockSecrets(Arc<Lock>);

/// A failure of the box in the words of `SecretStore`, as the app's own
/// store has it (`messenger-app`, `commands::lock_box`): what an error says
/// of the value is the lock's word (`SecretBox::read`, `BoxFailure::of`). `Crypto` only
/// for a value no key of this device opens; a value under a replaced key
/// that is still closed, like any failure of the store, is `Storage`.
fn box_error(f: veydan_lock::BoxFailure) -> messenger_core::MessengerError {
    use messenger_core::MessengerError;
    match f {
        veydan_lock::BoxFailure::Locked => MessengerError::SecretsLocked,
        veydan_lock::BoxFailure::Undecryptable => MessengerError::Crypto(veydan_lock::Error::DecryptFailed.to_string()),
        veydan_lock::BoxFailure::Store(m) => MessengerError::Storage(m),
    }
}

#[async_trait::async_trait]
impl SecretStore for LockSecrets {
    async fn get(&self, key: &str) -> messenger_core::Result<Option<Zeroizing<Vec<u8>>>> {
        self.0.secret_box(SECRET_BOX).read(key).await.map_err(box_error)
    }
    async fn put(&self, key: &str, value: &[u8]) -> messenger_core::Result<()> {
        self.0.secret_box(SECRET_BOX).put(key, value).await.map_err(|e| box_error(veydan_lock::BoxFailure::of(e)))
    }
    async fn delete(&self, key: &str) -> messenger_core::Result<()> {
        self.0.secret_box(SECRET_BOX).delete(key).await.map_err(|e| box_error(veydan_lock::BoxFailure::of(e)))
    }
    async fn is_unlocked(&self) -> bool {
        self.0.secret_box(SECRET_BOX).is_unlocked()
    }
}

/// A chat a share may go to, as the extension lists it.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ChatRow {
    pub id: String,
    pub title: String,
    /// `dm` or `group`.
    pub kind: String,
    pub last_message_at: Option<i64>,
}

/// The chats a share may go to: those a forward may go to (`forwardTarget`
/// of the page), the newest first. Shaped from what the runtime lists.
pub fn targets(chats: impl IntoIterator<Item = messenger_dm_view::ChatView>) -> Vec<ChatRow> {
    let mut rows: Vec<ChatRow> = chats
        .into_iter()
        .filter(|c| c.can_send && !c.archived && !c.banned && !c.bot)
        .filter(|c| match c.kind.as_str() {
            "group" => c.id.starts_with("group:"),
            "dm" => c.id.starts_with("dm:") && c.is_contact && c.mode == "full_chat",
            _ => false,
        })
        .map(|c| ChatRow { id: c.id, title: c.title, kind: c.kind, last_message_at: c.last_message_at })
        .collect();
    rows.sort_by(|a, b| b.last_message_at.cmp(&a.last_message_at).then_with(|| a.title.cmp(&b.title)));
    rows
}

/// The view of a chat as the dm crate names it, reached through the runtime's re-export.
mod messenger_dm_view {
    pub use messenger_runtime::ChatView;
}

/// The session opened over the data at `data_dir` (what `veydan_share_open` does); the example `probe` runs it on a computer.
#[doc(hidden)]
pub async fn open(data_dir: &Path, secret: Option<&str>) -> Result<(Arc<Lock>, Arc<MessengerRuntime>), (i32, String)> {
    let db = data_dir.join(DB_FILE);
    if !db.is_file() {
        return Err((ERROR, format!("no data file at {}", db.display())));
    }
    let pool = SqlitePoolOptions::new()
        .max_connections(3)
        .connect_with(SqliteConnectOptions::new().filename(&db))
        .await
        .map_err(|e| (ERROR, format!("the data file could not be opened: {e}")))?;
    // The extension knows no module of the product: it never moves what a
    // replaced key encrypted (the product does), and reads such a value as
    // a failure of the store.
    let lock = Arc::new(Lock::without_adoption(pool));
    lock.open_default().await.map_err(|e| (ERROR, format!("the lock could not be read: {e}")))?;
    if !lock.secret_box(SECRET_BOX).is_unlocked() {
        let Some(secret) = secret.filter(|s| !s.is_empty()) else {
            return Err((LOCKED, "the app is locked".into()));
        };
        match lock.unlock(secret).await {
            Ok(true) => {}
            Ok(false) => return Err((LOCKED, "the secret does not open the lock".into())),
            // Not «wrong»: the secret was not tried, and asking for it
            // again at once would only be answered the same.
            Err(veydan_lock::Error::Wait(seconds)) => return Err((WAIT, seconds.to_string())),
            Err(e) => return Err((LOCKED, format!("the lock could not be opened: {e}"))),
        }
        if !lock.secret_box(SECRET_BOX).is_unlocked() {
            return Err((LOCKED, "the secret does not open the lock".into()));
        }
    }
    let secrets: Arc<dyn SecretStore> = Arc::new(LockSecrets(lock.clone()));
    let config = MessengerConfig::new(data_dir.join(MESSENGER_SUBDIR));
    let messenger = MessengerRuntime::start(config, secrets)
        .await
        .map_err(|e| (ERROR, format!("the messenger could not start: {e}")))?;
    match messenger.identity().get().await {
        Ok(Some(_)) => {}
        Ok(None) => return Err((NO_IDENTITY, "no identity".into())),
        Err(e) => return Err((ERROR, format!("the identity could not be read: {e}"))),
    }
    Ok((lock, Arc::new(messenger)))
}

/// Where the send stands, told to the extension.
pub type Progress<'a> = &'a mut dyn FnMut(i32, u64, u64);

/// A send and its wait (what `veydan_share_send` does); the example `probe` runs it on a computer.
#[doc(hidden)]
pub async fn send(messenger: &MessengerRuntime, chat_id: &str, text: Option<&str>, paths: &[PathBuf], progress: Progress<'_>) -> Result<(), String> {
    progress(STAGE_PREPARING, 0, 0);
    let text = text.map(str::trim).filter(|t| !t.is_empty());
    // The views the sends answer are placeholders: a file's message gets its
    // id when it goes out. What is watched instead: the uploads under way,
    // then the messages of mine the chat holds from this moment on.
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0) - 5;
    let expected = if paths.is_empty() {
        let Some(text) = text else {
            return Err("nothing to send".into());
        };
        messenger.dm_send_text(chat_id, text, None).await.map_err(|e| e.to_string())?;
        1
    } else {
        let batch = (paths.len() > 1).then(uuid_like);
        for (i, path) in paths.iter().enumerate() {
            let last = i + 1 == paths.len();
            messenger
                .dm_send_file_with(
                    chat_id,
                    path,
                    if last { text } else { None },
                    TextFormat::Plain,
                    batch.as_deref().map(|b| (b, Some(i as u32))),
                    messenger_runtime::PhotoQuality::Sd,
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        paths.len()
    };
    // The files go up, then the messages go out: watched until both are through.
    let started = Instant::now();
    loop {
        if started.elapsed() > SEND_TIMEOUT {
            return Err("the send did not finish in time".into());
        }
        let uploads: Vec<_> = messenger
            .media_transfers()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|t| t.direction == "up")
            .collect();
        if let Some(failed) = uploads.iter().find(|t| t.status == "failed") {
            return Err(failed.failure_reason.clone().unwrap_or_else(|| "the upload failed".into()));
        }
        if !uploads.is_empty() {
            let total: u64 = uploads.iter().map(|t| t.size).sum();
            let done: u64 = uploads.iter().map(|t| t.done_bytes.min(t.size)).sum();
            progress(STAGE_UPLOADING, done, total);
        } else {
            progress(STAGE_SENDING, 0, 0);
            let recent = messenger.messages(chat_id, None, 100).await.map_err(|e| e.to_string())?;
            let mine: Vec<_> = recent.iter().filter(|m| m.direction == "out" && m.created_at >= since).collect();
            if mine.iter().any(|m| m.status == "failed") {
                return Err("the message could not be sent".into());
            }
            let out = mine.iter().filter(|m| m.status == "sent" || m.status == "received").count();
            if out >= expected {
                progress(STAGE_DONE, 0, 0);
                return Ok(());
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// A batch id of the album: what `valid_batch` of the media crate takes (a UUID).
fn uuid_like() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&now.to_le_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn c_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller hands a NUL-terminated string that outlives the call.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

#[doc(hidden)]
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()
}

/// # Safety
/// `data_dir` is a NUL-terminated path; `secret` the same or NULL.
#[no_mangle]
pub unsafe extern "C" fn veydan_share_open(data_dir: *const c_char, secret: *const c_char) -> i32 {
    veydan_share_close();
    let Some(dir) = c_str(data_dir) else {
        return fail("no data folder given");
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => return fail(e),
    };
    match rt.block_on(open(Path::new(dir), c_str(secret))) {
        Ok((lock, messenger)) => {
            *SESSION.lock().unwrap_or_else(|p| p.into_inner()) = Some(Session { rt, lock, messenger });
            OK
        }
        Err((code, why)) => {
            *LAST_ERROR.lock().unwrap_or_else(|p| p.into_inner()) = Some(why);
            code
        }
    }
}

/// The chats a share may go to, as JSON; NULL without a session.
#[no_mangle]
pub extern "C" fn veydan_share_chats() -> *mut c_char {
    let guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = guard.as_ref() else {
        fail("no session");
        return std::ptr::null_mut();
    };
    match s.rt.block_on(s.messenger.chats(false)) {
        Ok(chats) => match serde_json::to_string(&targets(chats)) {
            Ok(json) => CString::new(json).map(CString::into_raw).unwrap_or(std::ptr::null_mut()),
            Err(e) => {
                fail(e);
                std::ptr::null_mut()
            }
        },
        Err(e) => {
            fail(e);
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// The strings are NUL-terminated (`text` and `paths_json` may be NULL); `progress` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn veydan_share_send(
    chat_id: *const c_char,
    text: *const c_char,
    paths_json: *const c_char,
    progress: Option<unsafe extern "C" fn(*mut c_void, i32, u64, u64)>,
    ctx: *mut c_void,
) -> i32 {
    let Some(chat_id) = c_str(chat_id) else {
        return fail("no chat");
    };
    let paths: Vec<PathBuf> = match c_str(paths_json) {
        Some(json) if !json.trim().is_empty() => match serde_json::from_str::<Vec<String>>(json) {
            Ok(list) => list.into_iter().map(PathBuf::from).collect(),
            Err(e) => return fail(format!("the files are not a list: {e}")),
        },
        _ => Vec::new(),
    };
    let guard = SESSION.lock().unwrap_or_else(|p| p.into_inner());
    let Some(s) = guard.as_ref() else {
        return fail("no session");
    };
    let mut report = |stage: i32, done: u64, total: u64| {
        if let Some(f) = progress {
            // SAFETY: the extension's callback, with the context it gave.
            unsafe { f(ctx, stage, done, total) };
        }
    };
    match s.rt.block_on(send(&s.messenger, chat_id, c_str(text), &paths, &mut report)) {
        Ok(()) => OK,
        Err(e) => fail(e),
    }
}

#[no_mangle]
pub extern "C" fn veydan_share_error() -> *mut c_char {
    let e = LAST_ERROR.lock().unwrap_or_else(|p| p.into_inner()).clone();
    e.and_then(|e| CString::new(e).ok()).map(CString::into_raw).unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn veydan_share_close() {
    let taken = SESSION.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(s) = taken {
        s.rt.block_on(s.messenger.shutdown());
        // The runtime's threads end with it; a hanging task is given a moment.
        s.rt.shutdown_timeout(Duration::from_secs(3));
    }
}

/// # Safety
/// `s` came from this library and is freed once.
#[no_mangle]
pub unsafe extern "C" fn veydan_share_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(id: &str, kind: &str, over: impl FnOnce(&mut messenger_dm_view::ChatView)) -> messenger_dm_view::ChatView {
        let mut c: messenger_dm_view::ChatView = serde_json::from_value(serde_json::json!({
            "id": id, "kind": kind, "peer_pubkey": null, "peer_npub": null, "title": id, "picture": null, "is_contact": true, "is_muted": false, "unread": 0,
            "last_message_at": null, "last_preview": null, "pinned": false, "archived": false, "mode": if kind == "group" { "group" } else { "full_chat" },
            "can_send": true, "bot": false, "banned": false,
        }))
        .expect("a chat view from its JSON");
        over(&mut c);
        c
    }

    #[test]
    fn the_chats_of_a_forward_are_offered_the_newest_first() {
        let rows = targets(vec![
            chat("dm:a", "dm", |c| c.last_message_at = Some(10)),
            chat("dm:b", "dm", |c| c.last_message_at = Some(20)),
            chat("group:g", "group", |c| c.last_message_at = None),
            chat("dm:x", "dm", |c| c.archived = true),
            chat("dm:y", "dm", |c| c.can_send = false),
            chat("dm:z", "dm", |c| c.mode = "request".into()),
            chat("channel:c", "channel", |_| {}),
        ]);
        assert_eq!(rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["dm:b", "dm:a", "group:g"]);
        assert_eq!(rows[2].kind, "group");
    }

    #[test]
    fn a_batch_id_has_the_shape_of_a_uuid() {
        let b = uuid_like();
        assert_eq!(b.len(), 36);
        assert_eq!(b.split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
    }

    /// A data file with the tables of the lock, as the app makes it.
    async fn data_file(path: &Path) -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(path).create_if_missing(true))
            .await
            .unwrap();
        let settings = "CREATE TABLE app_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)";
        for step in veydan_lock::SCHEMA_STEPS.iter().chain([&settings]) {
            sqlx::query(sqlx::AssertSqlSafe(*step)).execute(&pool).await.unwrap();
        }
        pool
    }

    /// The store of the extension over a real lock (the mapping of the
    /// app's own store): after a synced row brought another vault key, the
    /// secret of the account that the replaced key encrypted is no value
    /// «that does not read» but a failure of the store — neither a secret
    /// brought to confirm the device (`pq_adopt`), nor an install, nor the
    /// reset of the account writes over it — and once the old PIN is named
    /// it reads as it was. A value no key of the device opens is written
    /// over by a secret brought, and by nothing else that comes from
    /// elsewhere (`pq_install`).
    #[test]
    fn the_secret_under_a_replaced_key_that_waits_is_never_written_over() {
        use messenger_core::MessengerError;
        use messenger_runtime::pqaccount::PqAdopted;
        let rt = runtime().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = data_file(&dir.path().join("a.db")).await;
            let lock = Arc::new(Lock::new(db.clone()));
            lock.open_default().await.unwrap();
            lock.set(Some("4821".into()), None, Some("pin".into()), None).await.unwrap();
            let config = MessengerConfig::new(dir.path().join(MESSENGER_SUBDIR));
            let messenger = MessengerRuntime::start(config, Arc::new(LockSecrets(lock.clone()))).await.unwrap();
            // No relay is asked: the record of the account is the one kept here (none).
            messenger.relays().set_silent(true).await.unwrap();
            messenger.identity().create("a password").await.unwrap();
            let made = messenger.identity().pq_create().await.unwrap();

            // The row of another device, without a lock, takes the place of
            // this one's while the app is locked; the sync keeps the old wrap.
            let other = data_file(&dir.path().join("b.db")).await;
            let b = Lock::new(other.clone());
            b.open_default().await.unwrap();
            b.secret_box("x").put("k", b"v").await.unwrap();
            let theirs = veydan_lock::key_id(&other).await.unwrap().unwrap();
            other.close().await;
            lock.lock();
            lock.keep_replaced_key(Some(&theirs)).await.unwrap();
            let mut conn = db.acquire().await.unwrap();
            let b_path = dir.path().join("b.db").display().to_string();
            sqlx::query("ATTACH DATABASE ? AS b").bind(b_path).execute(&mut *conn).await.unwrap();
            sqlx::query("DELETE FROM main.password_vault").execute(&mut *conn).await.unwrap();
            sqlx::query("INSERT INTO main.password_vault SELECT * FROM b.password_vault").execute(&mut *conn).await.unwrap();
            sqlx::query("DETACH DATABASE b").execute(&mut *conn).await.unwrap();
            drop(conn);
            lock.open_default().await.unwrap();
            assert_eq!(lock.closed_keys().await.unwrap(), 1);

            let identity = messenger.identity();
            assert!(matches!(identity.pq_stored().await, Err(MessengerError::Storage(_))));
            assert!(matches!(identity.pq_install([7; 32], 2).await, Err(MessengerError::Storage(_))));
            assert!(matches!(identity.pq_install_over_unreadable([7; 32], 2).await, Err(MessengerError::Storage(_))));
            assert!(matches!(messenger.pq_adopt(&[7; 32], 2).await, Err(MessengerError::Storage(_))), "an error to try again, no refusal");

            assert_eq!(lock.open_replaced_keys("4821").await.unwrap(), 0);
            let kept = identity.pq().await.unwrap().unwrap();
            assert_eq!(kept.generation, 1);
            assert!(kept.same_secret(&made.secret), "the secret is the one made here");

            // A value no key of the device opens: the AAD binds it to its
            // box and name, so one moved from another box is such a value.
            lock.secret_box("other").put("identity.pq", b"another box").await.unwrap();
            sqlx::query("DELETE FROM lock_secrets WHERE box = 'messenger' AND key = 'identity.pq'").execute(&db).await.unwrap();
            sqlx::query("UPDATE lock_secrets SET box = 'messenger' WHERE box = 'other'").execute(&db).await.unwrap();
            assert_eq!(lock.closed_keys().await.unwrap(), 0);
            assert!(matches!(identity.pq().await, Err(MessengerError::Crypto(_))));
            let refused = identity.pq_install([8; 32], 5).await.unwrap_err();
            assert!(matches!(&refused, MessengerError::Invalid(m) if m.starts_with("pq_unreadable:")), "{refused}");
            assert_eq!(messenger.pq_adopt(&[8; 32], 5).await.unwrap(), PqAdopted::Installed { generation: 5 });
            let taken = identity.pq().await.unwrap().unwrap();
            assert_eq!(taken.generation, 5);
            assert_eq!(*taken.secret.to_bytes(), [8; 32]);
            messenger.shutdown().await;
            db.close().await;
        });
    }

    /// Wrong secrets in a row cost a wait (`lock_state` of the data file,
    /// shared with the app), and during it the extension is told so with
    /// the seconds left — the right PIN included, which is not tried: it
    /// must not read as a wrong one (the review of pq/lock-rescue, M1).
    #[test]
    fn a_wait_after_wrong_secrets_is_told_as_a_wait_with_its_seconds() {
        let rt = runtime().unwrap();
        rt.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let db = data_file(&dir.path().join(DB_FILE)).await;
            let lock = Lock::new(db.clone());
            lock.open_default().await.unwrap();
            lock.set(Some("4821".into()), None, Some("pin".into()), None)
                .await
                .unwrap();
            drop(lock);

            assert_eq!(open(dir.path(), None).await.err().unwrap().0, LOCKED);
            for _ in 0..3 {
                assert_eq!(
                    open(dir.path(), Some("0000")).await.err().unwrap().0,
                    LOCKED
                );
            }
            // As after many more of them: the wait is long, whatever the clock of the test does.
            let counted = sqlx::query(
                "UPDATE lock_state SET value = 8 WHERE key = 'attempts_failed' AND value = 3",
            )
            .execute(&db)
            .await
            .unwrap();
            assert_eq!(
                counted.rows_affected(),
                1,
                "the three wrong secrets were counted in the data file"
            );
            for secret in ["0000", "4821"] {
                let (code, seconds) = open(dir.path(), Some(secret)).await.err().unwrap();
                assert_eq!(code, WAIT);
                assert!(seconds.parse::<u64>().unwrap() > 1, "{seconds}");
            }
            db.close().await;
        });
    }

    #[test]
    fn a_missing_data_file_is_refused_before_anything_opens() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime().unwrap();
        let err = rt.block_on(open(dir.path(), None)).err().unwrap();
        assert_eq!(err.0, ERROR);
        assert!(err.1.contains("no data file"));
    }
}
