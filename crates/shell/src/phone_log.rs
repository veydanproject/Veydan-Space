// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The terminal of a phone. An Android app's stdout and stderr go to
//! /dev/null, so every line the modules write for the owner's terminal
//! (`communities: …`, `sync: …`) was lost on a phone, and a join that
//! never reached its keeper left no trace there (живой запуск 2026-10-23).
//! Both are turned into a pipe at start; a thread hands each line to the
//! log of the system: logcat under the tag `veydan` on Android (`adb logcat
//! -s veydan`), the unified log on iOS, whose app writes its stdout nowhere
//! outside Xcode (subsystem `net.veydan`, category `veydan`: Console of a
//! Mac with the phone attached, or `log stream --predicate 'subsystem ==
//! "net.veydan"'`).

use std::ffi::c_int;
use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;

extern "C" {
    fn dup2(old: c_int, new: c_int) -> c_int;
}

#[cfg(target_os = "android")]
mod sink {
    use std::ffi::{c_char, c_int, CString};

    const TAG: &[u8] = b"veydan\0";
    /// `ANDROID_LOG_INFO` of `<android/log.h>`.
    const INFO: c_int = 4;
    /// logcat cuts a line at about 4 KB; longer ones go in pieces.
    pub(super) const PIECE: usize = 3800;

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    pub(super) fn write(piece: &[u8]) {
        let text: Vec<u8> = piece.iter().copied().filter(|b| *b != 0).collect();
        if let Ok(text) = CString::new(text) {
            // SAFETY: both are NUL-terminated strings that outlive the call.
            unsafe { __android_log_write(INFO, TAG.as_ptr().cast(), text.as_ptr()) };
        }
    }
}

#[cfg(target_os = "ios")]
mod sink {
    use std::sync::OnceLock;

    /// The unified log keeps about 1 KB of a message; longer ones go in
    /// pieces. A piece may end inside a letter: it is written lossily.
    pub(super) const PIECE: usize = 1000;

    pub(super) fn write(piece: &[u8]) {
        static LOG: OnceLock<oslog::OsLog> = OnceLock::new();
        let log = LOG.get_or_init(|| oslog::OsLog::new("net.veydan", "veydan"));
        // `Default`, not `Info`: the system keeps lines of this level on the
        // device, so they can be collected after the fact, not only streamed.
        log.with_level(oslog::Level::Default, &String::from_utf8_lossy(piece));
    }
}

fn write(line: &[u8]) {
    for piece in line.chunks(sink::PIECE) {
        sink::write(piece);
    }
}

/// Once, before anything is written: stdout and stderr to the log of the
/// system. When the pipe or its reader cannot be made, they stay where they
/// were (a write to a pipe nobody reads would block or fail the app).
pub(crate) fn redirect() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(redirect_once);
    ONCE_HOOK.call_once(hook_panics);
}

static ONCE_HOOK: std::sync::Once = std::sync::Once::new();

/// A panic goes to the log of the system before the process dies. The
/// default hook writes it to stderr, which is the pipe above, and the
/// abort that follows a panic (the phones build with `panic = "abort"`)
/// kills the process before the thread of the pipe hands the line on: the
/// first run of Space 5.2.2 rc.8 on an iPhone died at every start and
/// left no word of why. Written straight to the sink, on the panicking
/// thread, then the hook that was there (stderr, the pipe) has its turn.
fn hook_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = format!("panicked: {info}");
        for piece in text.as_bytes().chunks(sink::PIECE) {
            sink::write(piece);
        }
        before(info);
    }));
}

fn redirect_once() {
    let Ok((reader, writer)) = std::io::pipe() else { return };
    let spawned = std::thread::Builder::new().name("phone-log".into()).spawn(move || {
        let mut lines = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            match lines.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
                        line.pop();
                    }
                    write(&line);
                }
            }
        }
    });
    if spawned.is_err() {
        return;
    }
    // SAFETY: dup2 on descriptors this process holds; the pipe's end stays
    // open as 1 and 2 after `writer` is dropped.
    unsafe {
        dup2(writer.as_raw_fd(), 1);
        dup2(writer.as_raw_fd(), 2);
    }
}
