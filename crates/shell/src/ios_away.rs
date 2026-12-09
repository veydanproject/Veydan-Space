// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The app off the screen of an iPhone and back: the databases close
//! before the system freezes it (`sqlite-gate`), and the cycle of the sync
//! runs as Android's `Suspended` and `Resumed` start it
//! (`veydan_sync_host::edits::app_moved`).
//!
//! The data lives in the container of the app group (`crate::ios_group`),
//! and an app frozen with a lock on a file there is killed
//! (`RUNNINGBOARD 0xdead10cc`, the TestFlight build 5.2.3 (87.1.0) 55 s
//! after its start). UIKit says when the app leaves the screen and comes
//! back (`UIApplicationDidEnterBackgroundNotification`,
//! `UIApplicationWillEnterForegroundNotification`, posted on the scene path
//! too, where tao sends no `Suspended` and no `Resumed`: UIKit calls the
//! scene's delegate, not `applicationWillResignActive:` of the app's, and
//! the scene's delegate of tao sends only `Focused`); the background task of
//! `UIApplication` keeps the app running while a connection is open.
//! `beginBackgroundTask…` and `endBackgroundTask` may be called from any
//! thread; the application is taken once, on the main thread.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString};
use objc2_ui_kit::{
    UIApplication, UIApplicationDidEnterBackgroundNotification, UIApplicationState,
    UIApplicationWillEnterForegroundNotification, UIBackgroundTaskInvalid,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering};

/// The shared application, kept for the life of the process.
static APP: AtomicPtr<UIApplication> = AtomicPtr::new(std::ptr::null_mut());

struct Tasks;

impl sqlite_gate::Keeper for Tasks {
    fn begin(&self) -> Option<usize> {
        let app = APP.load(Ordering::SeqCst);
        if app.is_null() {
            return None;
        }
        let handler = RcBlock::new(sqlite_gate::expired);
        // SAFETY: the application lives as long as the process; the method
        // may be called from any thread (Apple's documentation of
        // `beginBackgroundTask(withName:expirationHandler:)`).
        let task = unsafe {
            (*app).beginBackgroundTaskWithName_expirationHandler(
                Some(&NSString::from_str("veydan.databases")),
                Some(&handler),
            )
        };
        // SAFETY: a constant of UIKit.
        (task != unsafe { UIBackgroundTaskInvalid }).then_some(task)
    }

    fn end(&self, task: usize) {
        let app = APP.load(Ordering::SeqCst);
        if !app.is_null() {
            // SAFETY: as in `begin`; `endBackgroundTask` too may be called
            // from any thread.
            unsafe { (*app).endBackgroundTask(task) };
        }
    }
}

/// Turns the gate on and listens to UIKit. On the main thread, before the
/// data file opens: a pool opened before is not watched.
pub(crate) fn setup() {
    let Some(main) = MainThreadMarker::new() else {
        eprintln!("ios: not on the main thread, the databases stay open in the background");
        return;
    };
    let app = UIApplication::sharedApplication(main);
    APP.store(Retained::into_raw(app.clone()), Ordering::SeqCst);
    if !sqlite_gate::enable(Tasks, |job| {
        tauri::async_runtime::spawn(job);
    }) {
        return;
    }
    let center = NSNotificationCenter::defaultCenter();
    let away = RcBlock::new(|_: NonNull<NSNotification>| left());
    let back = RcBlock::new(|_: NonNull<NSNotification>| came_back());
    // SAFETY: names of UIKit; no object to filter by, no queue: the blocks
    // run on the thread that posts, the main one. The observers stay for the
    // life of the process.
    unsafe {
        std::mem::forget(center.addObserverForName_object_queue_usingBlock(
            Some(UIApplicationDidEnterBackgroundNotification),
            None,
            None,
            &away,
        ));
        std::mem::forget(center.addObserverForName_object_queue_usingBlock(
            Some(UIApplicationWillEnterForegroundNotification),
            None,
            None,
            &back,
        ));
    }
    // Started in the background (a push): no notification says so. A start
    // by a tap is in the background too until the scene connects, and
    // `WillEnterForeground` follows within a second (the simulator,
    // 2026-11-29): the gate alone, no cycle of the sync for it.
    if app.applicationState() == UIApplicationState::Background {
        sqlite_gate::background();
    }
}

/// Off the screen: what was just written leaves for the other devices
/// (`edits::app_moved`, the `Suspended` of Android), and the databases close
/// once nothing uses them.
fn left() {
    eprintln!("ios: the app left the screen");
    veydan_sync_host::edits::app_moved(false);
    crate::required::app_moved(false);
    sqlite_gate::background();
}

/// Back on the screen: the pools keep their connections again, and what the
/// other devices wrote meanwhile comes in.
fn came_back() {
    eprintln!("ios: the app is back on the screen");
    sqlite_gate::foreground();
    veydan_sync_host::edits::app_moved(true);
    crate::required::app_moved(true);
}
