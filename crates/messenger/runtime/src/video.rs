// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What the runtime keeps for the videos written anew before their upload
//! (messenger-media `video`): the transcoder the host gave, the slots of
//! the encoder, and the word to stop each transcode under way, which a
//! pause or a cancel of its upload tells at once (`media_pause`,
//! `media_cancel`). The work itself is `media::UploadJob::transcode`.

use messenger_media::video::{Cancel, VideoTranscoder};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::Semaphore;

/// Shared by every upload of the runtime and every clone.
#[derive(Clone)]
pub(crate) struct Videos {
    /// The platform's codecs; none: every video goes as it is.
    transcoder: Arc<RwLock<Option<Arc<dyn VideoTranscoder>>>>,
    /// `VIDEO_SLOTS`, shared with the channels of the process.
    pub(crate) slots: Arc<Semaphore>,
    /// The word to stop each transcode under way, by transfer.
    running: Arc<Mutex<HashMap<String, Cancel>>>,
    /// The runtime ends: every transcode stops and leaves its row queued,
    /// for the next start to take up as interrupted.
    ended: Arc<AtomicBool>,
}

impl Default for Videos {
    fn default() -> Self {
        Self {
            transcoder: Arc::default(),
            slots: messenger_media::video::shared_slots(),
            running: Arc::default(),
            ended: Arc::default(),
        }
    }
}

/// One transcode under way: its word to stop, known to the runtime until
/// this is dropped.
pub(crate) struct Running {
    running: Arc<Mutex<HashMap<String, Cancel>>>,
    id: String,
    pub(crate) cancel: Cancel,
}

impl Drop for Running {
    fn drop(&mut self) {
        let mut map = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&self.id).is_some_and(|c| c.same(&self.cancel)) {
            map.remove(&self.id);
        }
    }
}

impl Videos {
    pub(crate) fn set(&self, transcoder: Option<Arc<dyn VideoTranscoder>>) {
        *self.transcoder.write().unwrap_or_else(|e| e.into_inner()) = transcoder;
    }

    pub(crate) fn transcoder(&self) -> Option<Arc<dyn VideoTranscoder>> {
        self.transcoder.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// A transcode of `id` starts: its word to stop is known from now on.
    /// Told already when the runtime has ended.
    pub(crate) fn start(&self, id: &str) -> Running {
        let cancel = Cancel::new();
        self.running.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), cancel.clone());
        if self.ended() {
            cancel.cancel();
        }
        Running { running: self.running.clone(), id: id.to_string(), cancel }
    }

    /// The upload of `id` was paused or cancelled: its transcode stops.
    pub(crate) fn stop(&self, id: &str) {
        if let Some(c) = self.running.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
            c.cancel();
        }
    }

    /// The runtime ends: every transcode stops.
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        for c in self.running.lock().unwrap_or_else(|e| e.into_inner()).values() {
            c.cancel();
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

/// A transcoder of the tests: the order of things, not the codecs (the
/// platforms test those).
#[cfg(test)]
pub(crate) mod fake {
    use messenger_media::video::{Cancel, OnProgress, Target, TranscodeError, Transcoded, VideoInfo, VideoTranscoder};
    use std::collections::VecDeque;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// What one transcode answers.
    #[derive(Clone, Debug)]
    pub(crate) enum Answer {
        /// Writes `FakeTranscoder::out_len` bytes.
        Write,
        Fail,
        Interrupt,
    }

    #[derive(Default)]
    pub(crate) struct FakeTranscoder {
        /// What every file is.
        pub(crate) info: Mutex<VideoInfo>,
        /// The bytes of a file written anew.
        pub(crate) out_len: Mutex<usize>,
        /// The answers of the next transcodes, in order; `Write` after them.
        pub(crate) script: Mutex<VecDeque<Answer>>,
        /// While set, a transcode waits for a permit of it, or for its cancel.
        pub(crate) gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        pub(crate) probes: AtomicUsize,
        /// While set, a probe fails.
        pub(crate) probe_fails: std::sync::atomic::AtomicBool,
        pub(crate) calls: AtomicUsize,
        pub(crate) running: AtomicUsize,
        pub(crate) most_at_once: AtomicUsize,
        pub(crate) cancelled: AtomicUsize,
        /// The sources and the targets asked for, in order.
        pub(crate) asked: Mutex<Vec<(PathBuf, Target)>>,
    }

    struct Under<'a>(&'a AtomicUsize);
    impl Drop for Under<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl FakeTranscoder {
        pub(crate) fn new(info: VideoInfo, out_len: usize) -> Arc<Self> {
            Arc::new(Self { info: Mutex::new(info), out_len: Mutex::new(out_len), ..Self::default() })
        }

        pub(crate) fn hold(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.gate.lock().unwrap() = Some(gate.clone());
            gate
        }
    }

    #[async_trait::async_trait]
    impl VideoTranscoder for FakeTranscoder {
        async fn probe(&self, _src: &Path) -> Result<VideoInfo, String> {
            self.probes.fetch_add(1, Ordering::SeqCst);
            if self.probe_fails.load(Ordering::SeqCst) {
                return Err("not a video the platform reads".into());
            }
            Ok(*self.info.lock().unwrap())
        }

        async fn transcode(&self, src: &Path, dst: &Path, target: Target, progress: OnProgress, cancel: Cancel) -> Result<Transcoded, TranscodeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.asked.lock().unwrap().push((src.to_path_buf(), target));
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_at_once.fetch_max(now, Ordering::SeqCst);
            let _under = Under(&self.running);
            // Half written, as a real encoder leaves it while it works.
            std::fs::write(dst, b"half").map_err(|e| TranscodeError::Failed(e.to_string()))?;
            progress(100);
            progress(50);
            progress(300);
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                tokio::select! {
                    permit = gate.acquire() => drop(permit),
                    _ = cancel.cancelled() => {}
                }
            }
            if cancel.is_cancelled() {
                // A careless platform: the half file stays for the caller.
                self.cancelled.fetch_add(1, Ordering::SeqCst);
                return Err(TranscodeError::Cancelled);
            }
            let answer = self.script.lock().unwrap().pop_front().unwrap_or(Answer::Write);
            match answer {
                Answer::Fail => Err(TranscodeError::Failed("no encoder".into())),
                Answer::Interrupt => Err(TranscodeError::Interrupted),
                Answer::Write => {
                    std::fs::write(dst, vec![9u8; *self.out_len.lock().unwrap()]).map_err(|e| TranscodeError::Failed(e.to_string()))?;
                    progress(1000);
                    let info = *self.info.lock().unwrap();
                    let (width, height) = messenger_media::video::output_dim(&info, target);
                    Ok(Transcoded { width, height, duration_ms: info.duration_ms + 7 })
                }
            }
        }
    }
}
