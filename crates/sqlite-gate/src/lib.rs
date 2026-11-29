// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The connections of SQLite an iPhone must find closed when it freezes the
//! app.
//!
//! An iPhone freezes an app soon after it leaves the screen, and kills it
//! (`RUNNINGBOARD 0xdead10cc`) when at that moment the app holds a lock on a
//! file in the container of its app group. The data of the app lives there,
//! for the share extension (`crates/shell/src/ios_group.rs`), and SQLite
//! keeps a lock on the `-shm` file of a database in WAL mode for as long as
//! a connection to it is open, idle or not: the TestFlight build 5.2.3
//! (87.1.0) was killed so 55 s after its start, its 13 connections idle.
//!
//! So, from the moment the platform says the app has left the screen
//! ([`background`]):
//! - a connection given back to its pool is closed, not kept ([`keep`]);
//! - the idle connections of every pool watched ([`watch`]) are closed;
//! - while one is still open, or a new one opens ([`connected`]), the app
//!   holds a background task of the platform ([`Keeper`]), which keeps the
//!   system from freezing it; when none has been open for [`QUIET`], the
//!   task ends and the system may freeze the app;
//! - when the time of the task runs out ([`expired`]), the task ends within
//!   [`LAST`], whatever is still open.
//!
//! Other file locks in the container go by the same rule: one held for a
//! moment of work keeps the app awake while its token lives ([`awake`]);
//! one held for the life of a service is let go when the gate says the app
//! is about to be frozen and taken again when it is back ([`listen`],
//! [`Moment`]), and work the time of the task ran out on is stopped then.
//!
//! Back on the screen ([`foreground`]) the pools keep their connections
//! again. A call goes on in the background with its audio: the app is not
//! frozen then, its connections close after each use and the task is held
//! until the call is over.
//!
//! Nothing of it happens until a platform turns it on ([`enable`]): on every
//! other system the hooks answer at once and a pool behaves as sqlx makes it.

use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Pool, Sqlite};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// How long no connection may have been open before the task ends: a send
/// that has just written and goes on over the network writes again soon.
pub const QUIET: Duration = Duration::from_secs(1);

/// What is left after the system says the time of the task is up: Apple
/// gives a few seconds before it kills an app that still holds its task.
pub const LAST: Duration = Duration::from_millis(1000);

/// How often the pools are looked at while the app is away.
pub const TICK: Duration = Duration::from_millis(100);

/// A future the platform runs on the runtime of the app.
pub type Job = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// The background task of the platform: on an iPhone,
/// `beginBackgroundTask` and `endBackgroundTask` of `UIApplication`, which
/// may be called from any thread.
pub trait Keeper: Send + Sync + 'static {
    /// A task that keeps the app running; `None` when the system gives none
    /// (its time is up).
    fn begin(&self) -> Option<usize>;
    /// The end of the task `begin` gave.
    fn end(&self, task: usize);
}

struct Platform {
    keeper: Box<dyn Keeper>,
    spawn: Box<dyn Fn(Job) + Send + Sync>,
}

static PLATFORM: OnceLock<Platform> = OnceLock::new();
/// The app is off the screen.
static AWAY: AtomicBool = AtomicBool::new(false);
/// The look at the pools (`settle`) runs.
static SETTLING: AtomicBool = AtomicBool::new(false);
static POOLS: Mutex<Vec<Pool<Sqlite>>> = Mutex::new(Vec::new());
/// The task held, if any. The platform is never called under this lock:
/// UIKit may want the main thread, which takes it too (`background`,
/// `foreground`).
static TASK: Mutex<Option<usize>> = Mutex::new(None);
/// When the task must end at the latest (`expired`).
static DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);
/// The tokens of [`awake`] alive.
static AWAKE: AtomicUsize = AtomicUsize::new(0);
/// How many looks at the pools there have been ([`looks`]).
static LOOKS: AtomicUsize = AtomicUsize::new(0);
type Listener = Arc<dyn Fn(Moment) + Send + Sync>;
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// What the gate tells those who [`listen`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// The task is about to end and the system may freeze the app: a lock
    /// held for the life of a service is let go now, before this returns.
    Sleep,
    /// The time of the task is up: work that holds a lock stops at once
    /// (its [`Awake`] goes); the task ends within [`LAST`].
    Expired,
    /// The app is back on the screen: what [`Moment::Sleep`] let go is
    /// taken again, what [`Moment::Expired`] stopped may go on.
    Back,
}

/// Keeps the app from being frozen while it lives, off the screen: a file
/// lock of a piece of work. On the screen, or with the gate off, it is a
/// count and nothing more.
#[must_use = "the app may be frozen as soon as the token is dropped"]
pub struct Awake(());

impl Drop for Awake {
    fn drop(&mut self) {
        AWAKE.fetch_sub(1, Ordering::SeqCst);
    }
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Turns the gate on, once: the platform's task and how it runs a future.
/// False when it was on already. Called before the first pool opens: a pool
/// opened before is not watched.
pub fn enable(keeper: impl Keeper, spawn: impl Fn(Job) + Send + Sync + 'static) -> bool {
    PLATFORM
        .set(Platform {
            keeper: Box::new(keeper),
            spawn: Box::new(spawn),
        })
        .is_ok()
}

fn platform() -> Option<&'static Platform> {
    PLATFORM.get()
}

fn away() -> bool {
    platform().is_some() && AWAY.load(Ordering::SeqCst)
}

/// A pool whose idle connections are closed when the app leaves the screen.
/// Nothing when the gate is off. The gate keeps the pool until it is
/// closed: a pool of the whole run.
pub fn watch(pool: &Pool<Sqlite>) {
    if platform().is_none() {
        return;
    }
    let mut pools = lock(&POOLS);
    pools.retain(|p| !p.is_closed());
    pools.push(pool.clone());
}

/// A token that keeps the app awake while it lives ([`Awake`]).
pub fn awake() -> Awake {
    AWAKE.fetch_add(1, Ordering::SeqCst);
    if away() {
        hold();
        settle();
    }
    Awake(())
}

/// `listener` hears every [`Moment`], on the thread the platform or the
/// gate is on: it must not block. Nothing when the gate is off. A listener
/// stays for the life of the process: one whose service is gone does
/// nothing.
pub fn listen(listener: impl Fn(Moment) + Send + Sync + 'static) {
    if platform().is_some() {
        lock(&LISTENERS).push(Arc::new(listener));
    }
}

/// How many times the pools have been looked at off the screen. A look is
/// followed by [`TICK`] before the next, so `looks() - n >= QUIET / TICK + 2`
/// means the gate has watched for longer than [`QUIET`] since it was `n`:
/// what a test waits for to know a task that should be held was not let go,
/// however slow the host.
pub fn looks() -> usize {
    LOOKS.load(Ordering::SeqCst)
}

/// The app is off the screen, as the gate knows it.
pub fn is_away() -> bool {
    away()
}

fn tell(moment: Moment) {
    let listeners = lock(&LISTENERS).clone();
    for listener in listeners {
        listener(moment);
    }
}

/// For `after_connect`: a connection opened off the screen holds the task
/// until it is closed.
pub fn connected() {
    if away() {
        hold();
        settle();
    }
}

/// For `after_release`: whether the pool keeps the connection given back.
/// Off the screen it is closed.
pub fn keep() -> bool {
    !away()
}

/// The hooks of the gate on a pool that has none of its own; a pool with
/// its own `after_connect` or `after_release` calls [`connected`] and
/// [`keep`] in them.
pub fn guard(options: SqlitePoolOptions) -> SqlitePoolOptions {
    options
        .after_connect(|_, _| {
            Box::pin(async {
                connected();
                Ok(())
            })
        })
        .after_release(|_, _| Box::pin(async { Ok(keep()) }))
}

/// The app has left the screen.
pub fn background() {
    if platform().is_none() {
        return;
    }
    AWAY.store(true, Ordering::SeqCst);
    *lock(&DEADLINE) = None;
    hold();
    settle();
}

/// The app is back on the screen: the pools keep their connections again.
pub fn foreground() {
    AWAY.store(false, Ordering::SeqCst);
    release();
    if platform().is_some() {
        tell(Moment::Back);
    }
}

/// The system says the time of the task is up: it ends within [`LAST`].
pub fn expired() {
    if platform().is_none() {
        return;
    }
    *lock(&DEADLINE) = Some(Instant::now() + LAST);
    tell(Moment::Expired);
    settle();
}

fn hold() {
    let Some(platform) = platform() else { return };
    if lock(&TASK).is_some() {
        return;
    }
    let Some(new) = platform.keeper.begin() else {
        return;
    };
    // Two connections opening at once began two tasks: one is kept.
    let spare = {
        let mut task = lock(&TASK);
        match *task {
            Some(_) => Some(new),
            None => {
                *task = Some(new);
                None
            }
        }
    };
    if let Some(id) = spare {
        platform.keeper.end(id);
    }
    // Back on the screen meanwhile: no task is needed there.
    if !away() {
        release();
    }
}

fn release() {
    let Some(platform) = platform() else { return };
    *lock(&DEADLINE) = None;
    let taken = lock(&TASK).take();
    if let Some(id) = taken {
        platform.keeper.end(id);
    }
}

/// Starts the look at the pools, unless it runs.
fn settle() {
    let Some(platform) = platform() else { return };
    if SETTLING.swap(true, Ordering::SeqCst) {
        return;
    }
    (platform.spawn)(Box::pin(run()));
}

async fn run() {
    let mut quiet_since: Option<Instant> = None;
    while away() {
        LOOKS.fetch_add(1, Ordering::SeqCst);
        let pools = lock(&POOLS).clone();
        let mut open = 0;
        for pool in pools.iter().filter(|p| !p.is_closed()) {
            while let Some(conn) = pool.try_acquire() {
                let _ = conn.close().await;
            }
            open += pool.size() as usize;
        }
        let awake = AWAKE.load(Ordering::SeqCst);
        open += awake;
        let now = Instant::now();
        let quiet = match open {
            0 => now.duration_since(*quiet_since.get_or_insert(now)) >= QUIET,
            _ => {
                quiet_since = None;
                false
            }
        };
        let late = lock(&DEADLINE).is_some_and(|at| now >= at);
        if quiet || late {
            match quiet {
                true => eprintln!("sqlite-gate: the databases are closed, the app may be frozen"),
                false => eprintln!("sqlite-gate: the time is up with {open} connections and locks open ({awake} locks)"),
            }
            // Before the task ends: a lock let go after it may be too late.
            tell(Moment::Sleep);
            release();
            break;
        }
        tokio::time::sleep(TICK).await;
    }
    SETTLING.store(false, Ordering::SeqCst);
    // A connection opened between the last look and now found the look
    // running and started none.
    if away() && lock(&TASK).is_some() {
        settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};

    #[derive(Clone, Default)]
    struct Tasks {
        begun: Arc<AtomicUsize>,
        ended: Arc<AtomicUsize>,
    }

    impl Keeper for Tasks {
        fn begin(&self) -> Option<usize> {
            Some(self.begun.fetch_add(1, Ordering::SeqCst) + 1)
        }
        fn end(&self, _task: usize) {
            self.ended.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Waits for `ok`. The bound is no oracle, only so a broken gate fails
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

    /// Waits until the gate has watched for longer than QUIET ([`looks`]).
    async fn past_quiet() {
        let from = looks();
        let enough = (QUIET.as_millis() / TICK.as_millis()) as usize + 2;
        until("the gate watched past QUIET", || looks() >= from + enough).await;
    }

    async fn touch(pool: &Pool<Sqlite>) {
        sqlx::query("INSERT INTO t (v) VALUES (1)")
            .execute(pool)
            .await
            .unwrap();
    }

    /// One test: the gate is a state of the process.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_connections_close_off_the_screen_and_the_task_ends_when_none_is_open() {
        let tasks = Tasks::default();
        assert!(enable(tasks.clone(), |job| {
            tokio::spawn(job);
        }));
        // Each moment, with how many tasks had ended when it was told.
        let heard: Arc<Mutex<Vec<(Moment, usize)>>> = Arc::default();
        {
            let heard = heard.clone();
            let ended = tasks.ended.clone();
            listen(move |m| {
                heard
                    .lock()
                    .unwrap()
                    .push((m, ended.load(Ordering::SeqCst)))
            });
        }
        let dir = std::env::temp_dir().join(format!("sqlite-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let options = SqliteConnectOptions::new()
            .filename(dir.join("t.db"))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = guard(SqlitePoolOptions::new().max_connections(3))
            .connect_with(options)
            .await
            .unwrap();
        watch(&pool);
        sqlx::query("CREATE TABLE t (v INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        touch(&pool).await;
        assert!(
            pool.size() >= 1,
            "on the screen the pool keeps its connection"
        );

        // Off the screen: the idle connection closes, then the task ends.
        background();
        assert_eq!(tasks.begun.load(Ordering::SeqCst), 1);
        until("the idle connection closed", || pool.size() == 0).await;
        until("the task ended", || tasks.ended.load(Ordering::SeqCst) == 1).await;

        // A write while away holds a task of its own and closes after.
        touch(&pool).await;
        assert_eq!(
            tasks.begun.load(Ordering::SeqCst),
            2,
            "a connection opened away holds a task"
        );
        until("the used connection closed", || pool.size() == 0).await;
        until("its task ended", || tasks.ended.load(Ordering::SeqCst) == 2).await;

        // The time runs out with a connection still in use: the task ends anyway.
        let held = pool.acquire().await.unwrap();
        assert_eq!(tasks.begun.load(Ordering::SeqCst), 3);
        expired();
        until("the task ended at the deadline", || {
            tasks.ended.load(Ordering::SeqCst) == 3
        })
        .await;
        drop(held);
        until("the last connection closed", || pool.size() == 0).await;

        // A lock of a piece of work keeps the app awake while its token lives.
        let token = awake();
        assert_eq!(
            tasks.begun.load(Ordering::SeqCst),
            4,
            "a token taken away holds a task"
        );
        past_quiet().await;
        assert_eq!(
            tasks.ended.load(Ordering::SeqCst),
            3,
            "the task is held while the token lives"
        );
        drop(token);
        until("the task ended after the token", || {
            tasks.ended.load(Ordering::SeqCst) == 4
        })
        .await;

        // Back on the screen the pool keeps its connections again.
        foreground();
        touch(&pool).await;
        // Given back to the pool and kept: idle, not closed.
        until("the connection kept on the screen", || pool.num_idle() >= 1).await;
        assert_eq!(
            tasks.begun.load(Ordering::SeqCst),
            4,
            "no task on the screen"
        );
        // Sleep is told before its task ends; the time up, before the last Sleep.
        assert_eq!(
            *heard.lock().unwrap(),
            vec![
                (Moment::Sleep, 0),
                (Moment::Sleep, 1),
                (Moment::Expired, 2),
                (Moment::Sleep, 2),
                (Moment::Sleep, 3),
                (Moment::Back, 4),
            ]
        );

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
