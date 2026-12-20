// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A video made ready before its upload, the same for a chat, a group and
//! a channel: written anew as H.264 + AAC in MP4 at the level the user
//! chose (`PhotoQuality`, one choice for the photos and the videos of a
//! sending: SD by default, HD, or the file as it is).
//!
//! The rules are here and are plain functions: what a file is (`VideoInfo`,
//! read by the platform), what a level asks (`target_of`), whether the file
//! goes as it is or is written anew (`plan`). The work itself is the
//! platform's own codecs behind `VideoTranscoder`, which the host gives
//! (`PlatformTranscoder`); a platform without one sends every video as it
//! is, as it did before the levels.

use crate::prepare::PhotoQuality;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

/// Videos written anew at once: one, on a phone and on a computer alike
/// (one hardware encoder, its memory and its heat); the others wait in the
/// preparing stage. Apart from `PHOTO_SLOTS`: the photos of an album do
/// not wait for its video.
pub const VIDEO_SLOTS: usize = 1;

/// A file already this close to the bitrate of its level goes as it is
/// (per cent of the level's).
pub const NEAR_ENOUGH: u64 = 125;

/// What a level asks of the video and of its sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// The shorter side of the picture, at most; never made larger.
    pub short_side: u32,
    /// Frames a second, at most.
    pub max_fps: u32,
    /// Bits a second of the picture.
    pub video_bps: u32,
    /// Bits a second of the sound, when the file has any.
    pub audio_bps: u32,
}

/// SD: 480 lines, 1 Mbit/s, about 8 MB a minute.
pub const SD: Target = Target { short_side: 480, max_fps: 30, video_bps: 1_000_000, audio_bps: 96_000 };
/// HD: 720 lines, 2.5 Mbit/s, about 20 MB a minute.
pub const HD: Target = Target { short_side: 720, max_fps: 30, video_bps: 2_500_000, audio_bps: 128_000 };

/// What `quality` asks of a video; `None` for Full: the file as it is.
pub fn target_of(quality: PhotoQuality) -> Option<Target> {
    match quality {
        PhotoQuality::Sd => Some(SD),
        PhotoQuality::Hd => Some(HD),
        PhotoQuality::Full => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    Mp4,
    Mov,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
    Vp9,
    Vp8,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodec {
    Aac,
    #[default]
    #[serde(other)]
    Other,
}

/// The sound of a video file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioInfo {
    pub codec: AudioCodec,
    /// Bits a second; 0 when the platform does not know.
    pub bps: u64,
    pub channels: u8,
    pub sample_rate: u32,
}

/// What the platform read of a video file. Also the answer of the phone's
/// plugin to `videoProbe`, as JSON in these names.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoInfo {
    pub container: Container,
    pub video: VideoCodec,
    /// The picture as it is coded, before `rotation`.
    pub width: u32,
    pub height: u32,
    /// How the player turns the picture: 0, 90, 180 or 270.
    pub rotation: u16,
    /// Frames a second; 0 when the platform does not know.
    pub fps: f32,
    /// Bits a second of the picture; 0 when the platform does not know.
    pub video_bps: u64,
    /// More than 8 bits a colour or a transfer other than SDR's (HLG, PQ,
    /// Dolby Vision).
    pub hdr: bool,
    pub audio: Option<AudioInfo>,
    pub duration_ms: u64,
}

impl VideoInfo {
    /// The picture as it is shown: turned as `rotation` says.
    pub fn upright(&self) -> (u32, u32) {
        if self.rotation % 180 == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// What becomes of a picked video at a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoPlan {
    /// It goes as it is: the level is Full, or the file is what every app
    /// plays and already small enough.
    AsIs,
    /// It is written anew to this.
    Transcode(Target),
}

/// See `VideoPlan`. A file goes as it is when it is H.264 without HDR in
/// MP4 or MOV, its sound AAC or none, and its picture within `NEAR_ENOUGH`
/// of the level's bitrate: writing it anew would cost minutes and make it
/// no smaller, whatever its frame is. Everything else is written anew:
/// HEVC, AV1 and VP9 always (an Android, a Windows and part of Linux do
/// not play them), HDR always (it shows pale without the tone mapping),
/// and a file whose bitrate the platform does not know. The bitrate asked
/// is never above the source's.
pub fn plan(info: &VideoInfo, quality: PhotoQuality) -> VideoPlan {
    let Some(mut target) = target_of(quality) else { return VideoPlan::AsIs };
    let common = matches!(info.container, Container::Mp4 | Container::Mov)
        && info.video == VideoCodec::H264
        && !info.hdr
        && info.audio.is_none_or(|a| a.codec == AudioCodec::Aac);
    let near = info.video_bps > 0 && info.video_bps * 100 <= u64::from(target.video_bps) * NEAR_ENOUGH;
    if common && near {
        return VideoPlan::AsIs;
    }
    if info.video_bps > 0 {
        target.video_bps = target.video_bps.min(u32::try_from(info.video_bps).unwrap_or(u32::MAX));
    }
    VideoPlan::Transcode(target)
}

/// The picture of `info` written to `target`, as it is shown: the shorter
/// side at most the target's, never larger than the source, the same
/// shape, both sides even (an H.264 encoder takes no odd side).
pub fn output_dim(info: &VideoInfo, target: Target) -> (u32, u32) {
    let (w, h) = info.upright();
    let short = w.min(h);
    if short == 0 {
        return (0, 0);
    }
    let even = |v: u64| u32::try_from((v.max(2) / 2) * 2).unwrap_or(u32::MAX);
    if short <= target.short_side {
        return (even(u64::from(w)), even(u64::from(h)));
    }
    // To the nearest even number: 3840 × 2160 at 480 lines is 854 wide.
    let scaled = |side: u32| even(u64::from(side) * u64::from(target.short_side) / u64::from(short) + 1);
    (scaled(w), scaled(h))
}

/// About how large `duration_ms` of video is at `target`: the bitrates
/// and two per cent of container.
pub fn expected_bytes(duration_ms: u64, target: Target, with_sound: bool) -> u64 {
    let bps = u64::from(target.video_bps) + if with_sound { u64::from(target.audio_bps) } else { 0 };
    bps.saturating_mul(duration_ms) / 8000 * 102 / 100
}

/// A video written anew.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcoded {
    /// The picture as it is shown.
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
}

/// Why a video was not written anew.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscodeError {
    /// `Cancel` was told; whatever was written of `dst` is gone.
    Cancelled,
    /// The system took the time away before the end (an iPhone whose app
    /// left the screen); whatever was written of `dst` is gone. It is
    /// written anew from the start once the app runs again.
    Interrupted,
    /// The platform could not read the file or write the new one; whatever
    /// was written of `dst` is gone. The file then goes as it is.
    Failed(String),
}

impl std::fmt::Display for TranscodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Interrupted => f.write_str("interrupted"),
            Self::Failed(why) => write!(f, "failed: {why}"),
        }
    }
}

/// Told how far a transcode is, in parts of a thousand; from any thread,
/// as often as the platform likes (the caller thins it out).
pub type OnProgress = Arc<dyn Fn(u16) + Send + Sync>;

/// The word to stop a transcode: a pause or a cancel of its upload.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(AtomicBool, Notify)>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Told once; every `cancelled` wakes, the ones that start later too.
    pub fn cancel(&self) {
        self.0 .0.store(true, Ordering::SeqCst);
        self.0 .1.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0 .0.load(Ordering::SeqCst)
    }

    /// The very same word (not another one told alike).
    pub fn same(&self, other: &Cancel) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Ends once `cancel` was called, before or after this started.
    pub async fn cancelled(&self) {
        loop {
            let told = self.0 .1.notified();
            tokio::pin!(told);
            // Registered before the flag is read: a `cancel` between the
            // two is not missed.
            told.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            told.await;
        }
    }
}

/// The platform's own codecs (Android: Media3 Transformer over MediaCodec;
/// iOS: AVFoundation). A platform without them has no transcoder, and a
/// video goes as it is.
#[async_trait::async_trait]
pub trait VideoTranscoder: Send + Sync {
    /// What the file at `src` is. `Err`: the platform does not read it,
    /// and it goes as it is.
    async fn probe(&self, src: &Path) -> Result<VideoInfo, String>;

    /// Writes `src` anew at `dst` (a path of a file that is not there, in
    /// a folder that is) as H.264 + AAC in MP4 with its index first: the
    /// picture at most `target.short_side` on its shorter side and never
    /// larger than the source, turned as the source is shown, at most
    /// `target.max_fps` frames a second, SDR; the sound, when the source
    /// has any, AAC; nothing of the place and the time it was taken.
    /// `src` is never changed. It ends early with `Cancelled` once
    /// `cancel` is told; on any `Err` nothing is left at `dst`.
    async fn transcode(&self, src: &Path, dst: &Path, target: Target, progress: OnProgress, cancel: Cancel) -> Result<Transcoded, TranscodeError>;
}

/// The transcoder of the platform, as the host keeps it for every module
/// that sends videos (a chat, a channel); absent where there is none.
#[derive(Clone)]
pub struct PlatformTranscoder(pub Arc<dyn VideoTranscoder>);

/// What the page is told of a picked video before it is sent, at a level
/// (`estimate`): whether this device writes videos anew at all, whether
/// this one goes as it is, how large it is and about how large it comes
/// out, and its length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Estimate {
    pub transcoder: bool,
    pub as_is: bool,
    /// Bytes of the file; 0 when it cannot be read.
    pub size: u64,
    /// About how many bytes it becomes; `None` when it goes as it is, or
    /// its length is not known.
    pub expected: Option<u64>,
    pub duration_ms: Option<u64>,
}

impl Estimate {
    /// The answer for a file nothing is read of (an empty path, a path
    /// the user did not pick): it goes as it is, its size unknown.
    pub fn unread(transcoder: bool) -> Self {
        Self { transcoder, as_is: true, ..Self::default() }
    }
}

/// How many readings of files `ProbeCache` keeps.
pub const PROBES_KEPT: usize = 16;

/// The last readings of files by the transcoder (`VideoTranscoder::probe`),
/// by the path, the length and the time of the last change of the file:
/// the page asks of the same file at every level it shows, and only the
/// first question reads it. A file changed since is read again; a reading
/// that failed is not kept. At most `PROBES_KEPT`, the oldest going first.
#[derive(Default)]
pub struct ProbeCache {
    kept: std::sync::Mutex<std::collections::VecDeque<(ProbeKey, VideoInfo)>>,
}

type ProbeKey = (std::path::PathBuf, u64, Option<std::time::SystemTime>);

impl ProbeCache {
    /// The one of the process: a chat's and a channel's composer ask of
    /// the same files.
    pub fn shared() -> &'static ProbeCache {
        static SHARED: std::sync::OnceLock<ProbeCache> = std::sync::OnceLock::new();
        SHARED.get_or_init(ProbeCache::default)
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, std::collections::VecDeque<(ProbeKey, VideoInfo)>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What `transcoder` reads of the file at `path`, read once while the
    /// file stays as it is (the composer's question may have read it).
    pub async fn read(&self, transcoder: &dyn VideoTranscoder, path: &Path) -> Result<VideoInfo, String> {
        let meta = tokio::fs::metadata(path).await.map_err(|e| e.to_string())?;
        self.probe(transcoder, path, (path.to_path_buf(), meta.len(), meta.modified().ok())).await
    }

    async fn probe(&self, transcoder: &dyn VideoTranscoder, path: &Path, key: ProbeKey) -> Result<VideoInfo, String> {
        if let Some((_, info)) = self.kept().iter().find(|(k, _)| *k == key) {
            return Ok(*info);
        }
        let info = transcoder.probe(path).await?;
        let mut kept = self.kept();
        if !kept.iter().any(|(k, _)| *k == key) {
            if kept.len() >= PROBES_KEPT {
                kept.pop_front();
            }
            kept.push_back((key, info));
        }
        Ok(info)
    }
}

/// `Estimate` of the file at `path` at `quality`: read by `transcoder`
/// when there is one (once while the file stays as it is, `probes`), and
/// decided as the upload decides (`plan`). It never fails: a file that
/// cannot be read, or a device without a transcoder, goes as it is (an
/// empty `path` tells only whether the device has one).
pub async fn estimate(transcoder: Option<&dyn VideoTranscoder>, path: &Path, quality: PhotoQuality, probes: &ProbeCache) -> Estimate {
    let meta = if path.as_os_str().is_empty() { None } else { tokio::fs::metadata(path).await.ok().filter(|m| m.is_file()) };
    let size = meta.as_ref().map_or(0, |m| m.len());
    let as_is = Estimate { size, ..Estimate::unread(transcoder.is_some()) };
    let (Some(transcoder), Some(meta)) = (transcoder, meta) else { return as_is };
    if size == 0 {
        return as_is;
    }
    let key = (path.to_path_buf(), size, meta.modified().ok());
    let Ok(info) = probes.probe(transcoder, path, key).await else { return as_is };
    let duration_ms = Some(info.duration_ms).filter(|d| *d > 0);
    match plan(&info, quality) {
        VideoPlan::AsIs => Estimate { duration_ms, ..as_is },
        VideoPlan::Transcode(target) => Estimate {
            as_is: false,
            expected: duration_ms.map(|d| expected_bytes(d, target, info.audio.is_some())),
            duration_ms,
            ..as_is
        },
    }
}

/// The `VIDEO_SLOTS` of the process: a chat's video and a channel's wait
/// for the same encoder. Each module takes its slots from here.
pub fn shared_slots() -> Arc<tokio::sync::Semaphore> {
    static SLOTS: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(VIDEO_SLOTS))).clone()
}

/// How often the page hears how far a transcode is, at the most; the
/// last word is always told.
pub const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// How far a transcode is, as the platform tells it from any thread,
/// thinned for the page: at most once every `PROGRESS_EVERY`, never a
/// smaller number than told already.
#[derive(Default)]
struct Ticks {
    /// The furthest the platform told, plus one; 0 before it told any.
    best: Arc<std::sync::atomic::AtomicU32>,
    woke: Arc<Notify>,
    /// The furthest told to the page; -1 before any.
    told: std::sync::atomic::AtomicI32,
}

impl Ticks {
    fn on_progress(&self) -> OnProgress {
        let (best, woke) = (self.best.clone(), self.woke.clone());
        Arc::new(move |v: u16| {
            best.fetch_max(u32::from(v.min(1000)) + 1, Ordering::SeqCst);
            woke.notify_one();
        })
    }

    /// Tells `tell` the furthest word, when it is further than the last told.
    fn flush(&self, tell: &impl Fn(u16)) {
        let best = self.best.load(Ordering::SeqCst);
        let Some(v) = best.checked_sub(1).and_then(|v| u16::try_from(v).ok()) else { return };
        if i32::from(v) > self.told.load(Ordering::SeqCst) {
            self.told.store(i32::from(v), Ordering::SeqCst);
            tell(v);
        }
    }

    async fn tell_each(&self, tell: &impl Fn(u16)) -> std::convert::Infallible {
        loop {
            self.woke.notified().await;
            self.flush(tell);
            tokio::time::sleep(PROGRESS_EVERY).await;
        }
    }
}

/// `transcoder.transcode`, its progress told to `tell` (thinned: at most
/// once every `PROGRESS_EVERY`, never going back, the last word told
/// before the end), stopped once `stop` ends (`cancel` is told, and the
/// transcode is waited for). The same for a chat and a channel.
#[allow(clippy::too_many_arguments)]
pub async fn transcode_told(
    transcoder: &dyn VideoTranscoder,
    src: &Path,
    dst: &Path,
    target: Target,
    cancel: &Cancel,
    tell: impl Fn(u16),
    stop: impl std::future::Future<Output = ()>,
) -> Result<Transcoded, TranscodeError> {
    let ticks = Ticks { told: std::sync::atomic::AtomicI32::new(-1), ..Ticks::default() };
    let work = transcoder.transcode(src, dst, target, ticks.on_progress(), cancel.clone());
    let stop = async {
        stop.await;
        cancel.cancel();
        std::future::pending::<std::convert::Infallible>().await
    };
    let done = tokio::select! {
        done = work => done,
        never = stop => match never {},
        never = ticks.tell_each(&tell) => match never {},
    };
    ticks.flush(&tell);
    done
}

/// What a transcode left at `part` (`<name>.mp4.part`) made the file that
/// goes (`<name>.mp4`), when it is smaller than the source of
/// `source_len` bytes: its path and size. `None`: the source goes as it
/// is, and nothing of the transcode is left.
pub async fn keep_if_smaller(part: &Path, source_len: u64) -> Option<(std::path::PathBuf, u64)> {
    let len = tokio::fs::metadata(part).await.ok()?.len();
    let done = part.with_extension("");
    if len == 0 || len >= source_len || tokio::fs::rename(part, &done).await.is_err() {
        let _ = tokio::fs::remove_file(part).await;
        return None;
    }
    Some((done, len))
}

/// How long a phone is given in a transcode its plugin runs, each limit
/// with its reason (`drive`). None of them may hold the one slot of the
/// videos for good.
#[derive(Clone, Copy, Debug)]
pub struct PhoneLimits {
    /// How often the phone is asked how far it is.
    pub poll: std::time::Duration,
    /// One question of the progress, or the cancel: the phone answers these
    /// at once; one that does not is not waited for (a failed question is
    /// no sign of life).
    pub ask: std::time::Duration,
    /// After a cancel or a stall: how long the phone's answer is waited for,
    /// since it deletes what it wrote before it answers; then it is given up.
    pub cancel_wait: std::time::Duration,
    /// No change of the progress for this long and no answer: the phone is
    /// stuck (a codec that hangs), or the app was frozen and thawed.
    pub stall: std::time::Duration,
}

/// How a transcode on the phone ended for the app (`drive`).
#[derive(Debug, PartialEq, Eq)]
pub enum Driven<T> {
    /// The phone answered.
    Answered(T),
    /// The app's cancel: the phone was told, and waited for within `cancel_wait`.
    Cancelled,
    /// The progress did not move for `stall`: the phone was told to stop, and
    /// waited for within `cancel_wait`.
    Stalled,
}

/// Waits for `call`, the phone's transcode: asks it how far it is
/// (`ask`, every `limits.poll`) and tells `tell` each further step below the
/// end; on `cancel`, or when the progress has not changed for
/// `limits.stall` since the call (a failed question is no change), tells it
/// to `stop` and waits for its answer at most `limits.cancel_wait`. Generic,
/// so that it is tested without a phone; the host drives its plugin with it.
pub async fn drive<T, Ask, AskF, Stop, StopF>(
    call: impl std::future::Future<Output = T>,
    mut ask: Ask,
    stop: Stop,
    cancel: &Cancel,
    tell: impl Fn(u16),
    limits: PhoneLimits,
) -> Driven<T>
where
    Ask: FnMut() -> AskF,
    AskF: std::future::Future<Output = Option<u16>>,
    Stop: FnOnce() -> StopF,
    StopF: std::future::Future<Output = ()>,
{
    tokio::pin!(call);
    let mut poll = tokio::time::interval(limits.poll);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seen = 0u16;
    let mut told = 0u16;
    let mut alive = tokio::time::Instant::now();
    let stalled = loop {
        tokio::select! {
            answer = &mut call => return Driven::Answered(answer),
            () = cancel.cancelled() => break false,
            _ = poll.tick() => {
                if let Ok(Some(p)) = tokio::time::timeout(limits.ask, ask()).await {
                    if p != seen {
                        seen = p;
                        alive = tokio::time::Instant::now();
                    }
                    if p > told && p < 1000 {
                        told = p;
                        tell(p);
                    }
                }
                if alive.elapsed() >= limits.stall {
                    break true;
                }
            }
        }
    };
    // One wait for both: the word to stop and the phone's answer after it.
    let until = tokio::time::Instant::now() + limits.cancel_wait;
    let _ = tokio::time::timeout_at(until, stop()).await;
    let _ = tokio::time::timeout_at(until, &mut call).await;
    if stalled {
        Driven::Stalled
    } else {
        Driven::Cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h264(width: u32, height: u32, video_bps: u64) -> VideoInfo {
        VideoInfo {
            container: Container::Mp4,
            video: VideoCodec::H264,
            width,
            height,
            fps: 30.0,
            video_bps,
            audio: Some(AudioInfo { codec: AudioCodec::Aac, bps: 128_000, channels: 2, sample_rate: 48_000 }),
            duration_ms: 60_000,
            ..VideoInfo::default()
        }
    }

    #[test]
    fn full_is_the_file_as_it_is() {
        let phone = VideoInfo { video: VideoCodec::Hevc, hdr: true, ..h264(3840, 2160, 50_000_000) };
        assert_eq!(plan(&phone, PhotoQuality::Full), VideoPlan::AsIs);
    }

    #[test]
    fn a_common_file_near_the_bitrate_of_its_level_goes_as_it_is() {
        // Whatever its frame: a screen recording of 1080 lines at 1.1 Mbit/s is no smaller written anew.
        assert_eq!(plan(&h264(1920, 1080, 1_100_000), PhotoQuality::Sd), VideoPlan::AsIs);
        assert_eq!(plan(&h264(1920, 1080, 1_250_000), PhotoQuality::Sd), VideoPlan::AsIs);
        assert_eq!(plan(&h264(1920, 1080, 1_250_001), PhotoQuality::Sd), VideoPlan::Transcode(SD));
        assert_eq!(plan(&h264(1920, 1080, 3_000_000), PhotoQuality::Hd), VideoPlan::AsIs);
        // Without sound, and in a MOV.
        let silent = VideoInfo { audio: None, container: Container::Mov, ..h264(640, 360, 600_000) };
        assert_eq!(plan(&silent, PhotoQuality::Sd), VideoPlan::AsIs);
    }

    #[test]
    fn what_not_every_app_plays_is_written_anew_however_small() {
        let small = h264(640, 360, 400_000);
        let asked = VideoPlan::Transcode(Target { video_bps: 400_000, ..SD });
        for codec in [VideoCodec::Hevc, VideoCodec::Av1, VideoCodec::Vp9, VideoCodec::Vp8, VideoCodec::Other] {
            assert_eq!(plan(&VideoInfo { video: codec, ..small }, PhotoQuality::Sd), asked, "{codec:?}");
        }
        assert_eq!(plan(&VideoInfo { hdr: true, ..small }, PhotoQuality::Sd), asked);
        assert_eq!(plan(&VideoInfo { container: Container::Other, ..small }, PhotoQuality::Sd), asked);
        let other_sound = Some(AudioInfo { codec: AudioCodec::Other, ..AudioInfo::default() });
        assert_eq!(plan(&VideoInfo { audio: other_sound, ..small }, PhotoQuality::Sd), asked);
        // A bitrate the platform does not know: the level's own.
        assert_eq!(plan(&h264(640, 360, 0), PhotoQuality::Sd), VideoPlan::Transcode(SD));
    }

    #[test]
    fn the_picture_keeps_its_shape_and_is_never_made_larger() {
        assert_eq!(output_dim(&h264(3840, 2160, 0), SD), (854, 480));
        assert_eq!(output_dim(&h264(1920, 1080, 0), HD), (1280, 720));
        // Shot upright: coded lying, turned by the player.
        let upright = VideoInfo { rotation: 90, ..h264(1920, 1080, 0) };
        assert_eq!(upright.upright(), (1080, 1920));
        assert_eq!(output_dim(&upright, SD), (480, 854));
        // Smaller than the level: as it is, sides made even.
        assert_eq!(output_dim(&h264(641, 361, 0), SD), (640, 360));
        assert_eq!(output_dim(&h264(1080, 1080, 0), SD), (480, 480));
        assert_eq!(output_dim(&h264(0, 0, 0), SD), (0, 0));
    }

    #[test]
    fn a_minute_is_about_eight_megabytes_in_sd_and_twenty_in_hd() {
        let mb = |bytes: u64| bytes as f64 / 1_000_000.0;
        assert!((8.0..8.6).contains(&mb(expected_bytes(60_000, SD, true))));
        assert!((19.5..20.5).contains(&mb(expected_bytes(60_000, HD, true))));
        assert!(expected_bytes(60_000, SD, false) < expected_bytes(60_000, SD, true));
    }

    #[test]
    fn the_names_of_the_plugin_are_read() {
        let info: VideoInfo = serde_json::from_str(
            r#"{"container":"mov","video":"hevc","width":3840,"height":2160,"rotation":90,"fps":59.94,"videoBps":45000000,
                "hdr":true,"audio":{"codec":"aac","bps":192000,"channels":2,"sampleRate":44100},"durationMs":61234}"#,
        )
        .unwrap();
        assert_eq!((info.container, info.video, info.rotation, info.hdr), (Container::Mov, VideoCodec::Hevc, 90, true));
        assert_eq!(info.audio.unwrap().sample_rate, 44_100);
        // What a platform does not name is unknown, not an error.
        let bare: VideoInfo = serde_json::from_str(r#"{"container":"mkv","video":"theora","audio":{"codec":"opus"}}"#).unwrap();
        assert_eq!((bare.container, bare.video, bare.audio.unwrap().codec), (Container::Other, VideoCodec::Other, AudioCodec::Other));
        assert_eq!(serde_json::to_value(SD).unwrap()["shortSide"], 480);
    }

    #[tokio::test]
    async fn a_cancel_is_heard_before_and_after_it_is_waited_for() {
        let cancel = Cancel::new();
        assert!(!cancel.is_cancelled());
        let waits = tokio::spawn({
            let cancel = cancel.clone();
            async move { cancel.cancelled().await }
        });
        tokio::task::yield_now().await;
        cancel.cancel();
        waits.await.unwrap();
        // Told already: at once.
        cancel.cancelled().await;
        assert!(cancel.is_cancelled());
    }

    /// Tells `progress` as asked, then waits for its cancel when `hold`.
    struct Told {
        steps: Vec<u16>,
        hold: bool,
    }

    #[async_trait::async_trait]
    impl VideoTranscoder for Told {
        async fn probe(&self, _src: &Path) -> Result<VideoInfo, String> {
            Ok(VideoInfo::default())
        }

        async fn transcode(&self, _src: &Path, _dst: &Path, _target: Target, progress: OnProgress, cancel: Cancel) -> Result<Transcoded, TranscodeError> {
            for s in &self.steps {
                progress(*s);
            }
            if self.hold {
                cancel.cancelled().await;
                return Err(TranscodeError::Cancelled);
            }
            Ok(Transcoded { width: 2, height: 2, duration_ms: 1 })
        }
    }

    /// What the platform tells goes to the page thinned: never back, never
    /// over a thousand, the last word always told.
    #[tokio::test]
    async fn progress_is_told_never_back_and_to_its_end() {
        let told = std::sync::Mutex::new(Vec::new());
        let work = Told { steps: vec![10, 400, 200, 999, 5000], hold: false };
        let done = transcode_told(&work, Path::new("a"), Path::new("b"), SD, &Cancel::new(), |v| told.lock().unwrap().push(v), std::future::pending()).await;
        assert!(done.is_ok());
        let told = told.into_inner().unwrap();
        assert!(told.windows(2).all(|w| w[0] < w[1]), "{told:?}");
        assert_eq!(told.last(), Some(&1000), "{told:?}");
    }

    /// The end of `stop` tells the transcode to stop, and it is waited for.
    #[tokio::test]
    async fn a_stop_cancels_the_transcode() {
        let cancel = Cancel::new();
        let work = Told { steps: vec![], hold: true };
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let stop = async {
            let _ = rx.await;
        };
        let run = transcode_told(&work, Path::new("a"), Path::new("b"), SD, &cancel, |_| {}, stop);
        let (done, _) = tokio::join!(run, async { tx.send(()).unwrap() });
        assert_eq!(done, Err(TranscodeError::Cancelled));
        assert!(cancel.is_cancelled());
    }

    /// A file written anew takes its name only when it is smaller than its
    /// source; otherwise nothing of it is left.
    #[tokio::test]
    async fn only_a_smaller_file_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("clip.mp4.part");
        std::fs::write(&part, vec![0u8; 100]).unwrap();
        assert_eq!(keep_if_smaller(&part, 100).await, None);
        assert!(!part.exists());
        std::fs::write(&part, vec![0u8; 100]).unwrap();
        assert_eq!(keep_if_smaller(&part, 101).await, Some((dir.path().join("clip.mp4"), 100)));
        assert!(!part.exists() && dir.path().join("clip.mp4").exists());
    }

    /// The page's estimate: as the upload decides, never an error.
    #[tokio::test]
    async fn the_estimate_is_the_uploads_decision_and_never_fails() {
        struct Reads(Option<VideoInfo>);
        #[async_trait::async_trait]
        impl VideoTranscoder for Reads {
            async fn probe(&self, _src: &Path) -> Result<VideoInfo, String> {
                self.0.ok_or_else(|| "unreadable".to_string())
            }
            async fn transcode(&self, _: &Path, _: &Path, _: Target, _: OnProgress, _: Cancel) -> Result<Transcoded, TranscodeError> {
                Err(TranscodeError::Failed("not here".into()))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mov");
        std::fs::write(&file, vec![0u8; 1234]).unwrap();
        let phone = VideoInfo { video: VideoCodec::Hevc, ..h264(3840, 2160, 40_000_000) };
        let reads = Reads(Some(phone));
        let probes = ProbeCache::default();

        // No transcoder: as it is, its size told.
        let none = estimate(None, &file, PhotoQuality::Sd, &probes).await;
        assert_eq!(none, Estimate { transcoder: false, as_is: true, size: 1234, expected: None, duration_ms: None });
        // Only whether the device has one: an empty path, or one not there.
        for path in ["", "/nowhere/at/all.mp4"] {
            let asked = estimate(Some(&reads), Path::new(path), PhotoQuality::Sd, &probes).await;
            assert_eq!(asked, Estimate { transcoder: true, as_is: true, size: 0, expected: None, duration_ms: None }, "{path:?}");
        }
        let sd = estimate(Some(&reads), &file, PhotoQuality::Sd, &probes).await;
        assert_eq!((sd.as_is, sd.size, sd.duration_ms), (false, 1234, Some(60_000)));
        assert_eq!(sd.expected, Some(expected_bytes(60_000, SD, true)));
        let full = estimate(Some(&reads), &file, PhotoQuality::Full, &probes).await;
        assert_eq!((full.as_is, full.expected, full.duration_ms), (true, None, Some(60_000)));
        let common = estimate(Some(&Reads(Some(h264(640, 360, 800_000)))), &file, PhotoQuality::Sd, &ProbeCache::default()).await;
        assert_eq!((common.as_is, common.expected), (true, None));
        let unreadable = estimate(Some(&Reads(None)), &file, PhotoQuality::Sd, &ProbeCache::default()).await;
        assert_eq!(unreadable, Estimate { transcoder: true, as_is: true, size: 1234, expected: None, duration_ms: None });
        // The names the page reads.
        let json = serde_json::to_value(sd).unwrap();
        for name in ["transcoder", "as_is", "size", "expected", "duration_ms"] {
            assert!(json.get(name).is_some(), "{name}: {json}");
        }
    }

    /// Only the first question of a file reads it, at whatever level;
    /// a file changed since is read again, a failed reading is not kept,
    /// and no more than `PROBES_KEPT` are kept.
    #[tokio::test]
    async fn a_file_is_read_once_while_it_stays_as_it_is() {
        struct Counts(std::sync::atomic::AtomicUsize, AtomicBool);
        #[async_trait::async_trait]
        impl VideoTranscoder for Counts {
            async fn probe(&self, _src: &Path) -> Result<VideoInfo, String> {
                self.0.fetch_add(1, Ordering::SeqCst);
                if self.1.load(Ordering::SeqCst) {
                    return Err("unreadable".into());
                }
                Ok(VideoInfo { video: VideoCodec::Hevc, ..h264(3840, 2160, 40_000_000) })
            }
            async fn transcode(&self, _: &Path, _: &Path, _: Target, _: OnProgress, _: Cancel) -> Result<Transcoded, TranscodeError> {
                Err(TranscodeError::Failed("not here".into()))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mov");
        std::fs::write(&file, vec![0u8; 1234]).unwrap();
        let reads = Counts(0.into(), false.into());
        let probes = ProbeCache::default();
        let read = || reads.0.load(Ordering::SeqCst);

        for quality in [PhotoQuality::Sd, PhotoQuality::Hd, PhotoQuality::Full, PhotoQuality::Sd] {
            assert_eq!(estimate(Some(&reads), &file, quality, &probes).await.duration_ms, Some(60_000));
        }
        assert_eq!(read(), 1);
        // Changed: another length.
        std::fs::write(&file, vec![0u8; 4321]).unwrap();
        estimate(Some(&reads), &file, PhotoQuality::Sd, &probes).await;
        assert_eq!(read(), 2);
        // A reading that failed is asked again.
        let other = dir.path().join("other.mov");
        std::fs::write(&other, vec![0u8; 10]).unwrap();
        reads.1.store(true, Ordering::SeqCst);
        estimate(Some(&reads), &other, PhotoQuality::Sd, &probes).await;
        reads.1.store(false, Ordering::SeqCst);
        estimate(Some(&reads), &other, PhotoQuality::Sd, &probes).await;
        assert_eq!(read(), 4);
        // Many files: the oldest goes, the newest stay.
        for n in 0..PROBES_KEPT {
            let f = dir.path().join(format!("{n}.mov"));
            std::fs::write(&f, vec![0u8; 10]).unwrap();
            estimate(Some(&reads), &f, PhotoQuality::Sd, &probes).await;
        }
        assert_eq!(probes.kept().len(), PROBES_KEPT);
        let before = read();
        estimate(Some(&reads), &dir.path().join(format!("{}.mov", PROBES_KEPT - 1)), PhotoQuality::Sd, &probes).await;
        estimate(Some(&reads), &file, PhotoQuality::Sd, &probes).await;
        assert_eq!(read(), before + 1, "the newest kept, the first one gone");
    }

    /// Quick limits for the tests of `drive`: the same logic, in milliseconds.
    const QUICK: PhoneLimits = PhoneLimits {
        poll: std::time::Duration::from_millis(10),
        ask: std::time::Duration::from_millis(50),
        cancel_wait: std::time::Duration::from_millis(100),
        stall: std::time::Duration::from_millis(300),
    };

    /// What `drive` tells and asks: the steps told, the asks, the stops.
    #[derive(Default)]
    struct Phone {
        told: std::sync::Mutex<Vec<u16>>,
        asks: std::sync::atomic::AtomicU32,
        stops: std::sync::atomic::AtomicU32,
    }

    impl Phone {
        fn asked(&self) -> u32 {
            self.asks.fetch_add(1, Ordering::SeqCst) + 1
        }

        fn stopped(&self) -> u32 {
            self.stops.load(Ordering::SeqCst)
        }

        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }

        fn tell(&self, v: u16) {
            self.told.lock().unwrap().push(v);
        }
    }

    /// The phone's answer ends it; the steps are told forward only, never the end.
    #[tokio::test(start_paused = true)]
    async fn the_answer_of_the_phone_ends_it_and_its_steps_are_told_forward() {
        let phone = &Phone::default();
        let (done, answer) = tokio::sync::oneshot::channel::<u32>();
        let done = &std::sync::Mutex::new(Some(done));
        let steps = [100u16, 50, 300, 300, 1000, 999];
        let ask = move || async move {
            let n = phone.asked();
            if n as usize == steps.len() {
                if let Some(tx) = done.lock().unwrap().take() {
                    let _ = tx.send(7);
                }
            }
            steps.get(n as usize - 1).copied()
        };
        let stop = move || async move { phone.stop() };
        let driven = drive(async { answer.await.unwrap() }, ask, stop, &Cancel::new(), |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Answered(7));
        assert_eq!(*phone.told.lock().unwrap(), vec![100, 300, 999]);
        assert_eq!(phone.stopped(), 0);
    }

    /// A cancel tells the phone to stop and waits for its answer, which deletes the file.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_tells_the_phone_and_waits_for_its_answer() {
        let phone = &Phone::default();
        let (done, answer) = tokio::sync::oneshot::channel::<()>();
        let answered = AtomicBool::new(false);
        let cancel = Cancel::new();
        cancel.cancel();
        let call = async {
            let _ = answer.await;
            answered.store(true, Ordering::SeqCst);
        };
        let stop = move || async move {
            phone.stop();
            let _ = done.send(());
        };
        let driven = drive(call, || async { Some(0u16) }, stop, &cancel, |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Cancelled);
        assert_eq!(phone.stopped(), 1);
        assert!(answered.load(Ordering::SeqCst), "the phone's answer was waited for");
    }

    /// A phone that never answers after the cancel is given up: the slot is
    /// let go once `cancel_wait` is over, not before.
    #[tokio::test(start_paused = true)]
    async fn a_phone_that_never_answers_a_cancel_is_given_up() {
        let phone = &Phone::default();
        let cancel = Cancel::new();
        cancel.cancel();
        let stop = move || async move { phone.stop() };
        let started = tokio::time::Instant::now();
        let driven = drive(std::future::pending::<()>(), || async { Some(0u16) }, stop, &cancel, |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Cancelled);
        assert_eq!(phone.stopped(), 1);
        assert!(started.elapsed() >= QUICK.cancel_wait, "{:?}", started.elapsed());
    }

    /// A progress that does not move is a stall: the phone is told to stop,
    /// and it ends; not before the stall's time.
    #[tokio::test(start_paused = true)]
    async fn a_progress_that_does_not_move_is_a_stall() {
        let phone = &Phone::default();
        let stop = move || async move { phone.stop() };
        let started = tokio::time::Instant::now();
        let driven = drive(std::future::pending::<()>(), || async { Some(420u16) }, stop, &Cancel::new(), |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Stalled);
        assert_eq!(phone.stopped(), 1);
        assert_eq!(*phone.told.lock().unwrap(), vec![420]);
        assert!(started.elapsed() >= QUICK.stall, "{:?}", started.elapsed());
    }

    /// A question that fails, or that the phone never answers, is no sign of life.
    #[tokio::test(start_paused = true)]
    async fn a_failed_question_is_no_sign_of_life() {
        let phone = &Phone::default();
        let stop = move || async move { phone.stop() };
        let ask = move || async move {
            if phone.asked() % 2 == 0 {
                std::future::pending::<()>().await;
            }
            None
        };
        let driven = drive(std::future::pending::<()>(), ask, stop, &Cancel::new(), |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Stalled);
        assert!(phone.told.lock().unwrap().is_empty());
        assert_eq!(phone.stopped(), 1);
    }

    /// A progress that moves keeps it going past the stall's time.
    #[tokio::test(start_paused = true)]
    async fn a_progress_that_moves_is_life() {
        let phone = &Phone::default();
        let (done, answer) = tokio::sync::oneshot::channel::<()>();
        let done = &std::sync::Mutex::new(Some(done));
        // Ten times the stall's time in polls, one step each.
        let last = (QUICK.stall.as_millis() / QUICK.poll.as_millis() * 10) as u32;
        let ask = move || async move {
            let n = phone.asked();
            if n >= last {
                if let Some(tx) = done.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
            Some(u16::try_from(n).unwrap_or(999).min(999))
        };
        let stop = move || async move { phone.stop() };
        let started = tokio::time::Instant::now();
        let driven = drive(async { answer.await.unwrap() }, ask, stop, &Cancel::new(), |v| phone.tell(v), QUICK).await;
        assert_eq!(driven, Driven::Answered(()));
        assert_eq!(phone.stopped(), 0);
        assert!(started.elapsed() > QUICK.stall * 5, "it went on past the stall's time: {:?}", started.elapsed());
    }
}
