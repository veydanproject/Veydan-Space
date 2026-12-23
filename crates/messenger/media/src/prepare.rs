// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A file made ready before its upload, the same for a chat, a group and
//! a channel: a photo made smaller to the level the user chose
//! (`PhotoQuality`: SD by default, HD, or the file as it is), the size a
//! picture is shown at, the small preview the message carries (`thumb`),
//! and the frame of a video the UI took (`Poster`). Only pixels go:
//! nothing of the source survives in what is made here. A photo that is
//! not made smaller (Full, one within its level, one seen through) goes
//! without what its file tells of the shot all the same: the same picture,
//! its metadata taken out (`strip`), written beside as a file of the app.

use crate::descriptor::MAX_THUMB_BYTES;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use std::path::Path;

/// A photo sent in SD (the default) has its longer side at most this; as
/// the earlier app did.
pub const PHOTO_SIDE: u32 = 1280;
/// The JPEG quality of a photo made smaller in SD.
pub const PHOTO_QUALITY: u8 = 78;
/// A photo larger than this is made smaller in SD even when its sides are
/// within `PHOTO_SIDE`.
pub const PHOTO_MAX_BYTES: u64 = 1024 * 1024;
/// A photo sent in HD has its longer side at most this.
pub const PHOTO_HD_SIDE: u32 = 2560;
/// The JPEG quality of a photo made smaller in HD.
pub const PHOTO_HD_QUALITY: u8 = 85;
/// A photo larger than this is made smaller in HD even when its sides are
/// within `PHOTO_HD_SIDE`.
pub const PHOTO_HD_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// How a photo goes, as the user chose it when it was sent: `sd` (the
/// default) and `hd` made smaller to their bounds, `full` the file as it
/// is. Only this device knows it: it is kept with the file's upload
/// (a chat's placeholder, `FIELD`; a channel's upload row) and never
/// travels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhotoQuality {
    #[default]
    Sd,
    Hd,
    Full,
}

impl PhotoQuality {
    /// The name of the field of a chat's placeholder that keeps the level
    /// (`as_str`), written only when it is not `sd`.
    pub const FIELD: &'static str = "quality";
    /// The field an app before the levels wrote for a photo sent as it
    /// is (`true`): read as `full`, never written any more.
    pub const LEGACY_FIELD: &'static str = "original";

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sd => "sd",
            Self::Hd => "hd",
            Self::Full => "full",
        }
    }

    /// The level a name says; `None` for a name that is no level.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sd" => Some(Self::Sd),
            "hd" => Some(Self::Hd),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    /// The level the page asked for: left out or unknown, `sd`.
    pub fn of_name(s: Option<&str>) -> Self {
        s.and_then(Self::parse).unwrap_or_default()
    }

    /// The level the fields of a chat's placeholder keep: `FIELD`, else
    /// `full` for the `original: true` of an app before the levels, else
    /// `sd`.
    pub fn of_fields(fields: &serde_json::Value) -> Self {
        if let Some(q) = fields.get(Self::FIELD).and_then(|v| v.as_str()).and_then(Self::parse) {
            return q;
        }
        if fields.get(Self::LEGACY_FIELD).and_then(|v| v.as_bool()) == Some(true) {
            return Self::Full;
        }
        Self::Sd
    }

    /// The longer side, the JPEG quality and the largest file that goes
    /// as it is; `None` for `full`, which is never made smaller.
    fn bounds(self) -> Option<(u32, u8, u64)> {
        match self {
            Self::Sd => Some((PHOTO_SIDE, PHOTO_QUALITY, PHOTO_MAX_BYTES)),
            Self::Hd => Some((PHOTO_HD_SIDE, PHOTO_HD_QUALITY, PHOTO_HD_MAX_BYTES)),
            Self::Full => None,
        }
    }
}
/// The first bytes of a picture read for its size.
const HEADER_BYTES: u64 = 512 * 1024;
/// The longer side of a preview carried in the message, tried smaller
/// until it fits `MAX_THUMB_BYTES`.
const THUMB_SIDES: [u32; 3] = [160, 96, 64];
/// A frame the UI hands over is never larger than this (base64).
pub const MAX_POSTER_B64: usize = 1024 * 1024;
/// Photos made smaller at once. Each holds its file and the decoded
/// picture in memory (hundreds of megabytes for a large one), and an album
/// reaches the preparing stage all together: the others wait in it. A
/// phone has less to spare.
pub const PHOTO_SLOTS: usize = if cfg!(any(target_os = "android", target_os = "ios")) { 1 } else { 2 };

/// A frame of a video the UI took from the picked file, shown before the
/// file is fetched: a JPEG (base64) and the size of the video, and its
/// length when the UI knows it (`<video>` read it). What the platform
/// reads of the file, or the transcoder writes, takes the place of the
/// length.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Poster {
    pub jpeg: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// The longest video a length handed over by the UI may say: a day, as a
/// recording's (anything longer is no length).
pub const MAX_DURATION_MS: u64 = 24 * 3600 * 1000;

impl Poster {
    /// The length the UI said, when it is one.
    pub fn duration(&self) -> Option<u64> {
        self.duration_ms.filter(|d| (1..=MAX_DURATION_MS).contains(d))
    }
}

/// A preview of a picture (any the avatar crate reads), written anew as a
/// small JPEG: base64 within `MAX_THUMB_BYTES`; `None` when it cannot be
/// read.
pub fn thumb_of(bytes: &[u8]) -> Option<String> {
    thumb_of_decoded(&messenger_avatar::decode(bytes).ok()?)
}

/// `thumb_of` the picture at `path`, within the avatar crate's limits.
pub fn thumb_of_file(path: &Path) -> Option<String> {
    if std::fs::metadata(path).ok()?.len() > messenger_avatar::MAX_INPUT_BYTES as u64 {
        return None;
    }
    thumb_of(&std::fs::read(path).ok()?)
}

/// What the frame of a video the UI took gives the message: its preview
/// (`thumb_of`) and the size of the video, each when it holds. It
/// decodes: called off the runtime's threads.
pub fn of_poster(p: &Poster) -> (Option<String>, Option<(u32, u32)>) {
    if p.jpeg.len() > MAX_POSTER_B64 {
        return (None, None);
    }
    let jpeg = B64.decode(p.jpeg.trim()).unwrap_or_default();
    let dim = ((1..=16384).contains(&p.width) && (1..=16384).contains(&p.height)).then_some((p.width, p.height));
    (thumb_of(&jpeg), dim)
}

/// The upright size of the picture at `path`, from its first bytes;
/// `None` when they do not tell it.
pub async fn picture_size(path: &Path) -> Option<(u32, u32)> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut head = Vec::new();
        std::fs::File::open(path).ok()?.take(HEADER_BYTES).read_to_end(&mut head).ok()?;
        messenger_avatar::upright_size(&head)
    })
    .await
    .ok()
    .flatten()
}

/// The largest picture whose metadata is taken out when it goes as it is:
/// it is read whole. A larger one goes untouched.
pub const MAX_CLEAN_BYTES: u64 = 256 * 1024 * 1024;

/// What goes in place of a photo's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goes {
    pub bytes: Vec<u8>,
    /// The size of the picture, upright, when its bytes tell it.
    pub dim: Option<(u32, u32)>,
    /// A JPEG made smaller; else the file itself without its metadata, in
    /// its own format.
    pub smaller: bool,
}

/// A photo read once for its sending (`for_sending`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForSending {
    /// What goes in place of the file; `None`: the file goes as it is.
    pub goes: Option<Goes>,
    /// The preview its message carries (`thumb_of`), when it decodes.
    pub thumb: Option<String>,
}

/// The photo at `path` made smaller to `quality`, when that is worth it:
/// a still JPEG, PNG or WebP with no pixel that can be seen through (an
/// alpha channel whose every pixel is opaque does not count) whose longer side is over the level's side
/// or whose file is over the level's largest file, written again as a
/// JPEG of the level's quality that is smaller than the file (never
/// larger in its sides). The JPEG and its size; `None` to send the file
/// as it is (always for `full`; also when it cannot be decoded). It
/// decodes: called off the runtime's threads.
pub fn smaller_photo(path: &Path, quality: PhotoQuality) -> Option<(Vec<u8>, (u32, u32))> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > messenger_avatar::MAX_INPUT_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    smaller_of(&bytes, quality).map(|(jpeg, dim, _)| (jpeg, dim))
}

/// `smaller_photo` of the bytes of a file, with the picture it decoded.
fn smaller_of(bytes: &[u8], quality: PhotoQuality) -> Option<(Vec<u8>, (u32, u32), messenger_avatar::Decoded)> {
    let (side, jpeg_quality, max_bytes) = quality.bounds()?;
    let len = bytes.len() as u64;
    if len > messenger_avatar::MAX_INPUT_BYTES as u64 || !messenger_avatar::still_photo(bytes) {
        return None;
    }
    let (w, h) = messenger_avatar::upright_size(bytes)?;
    if w.max(h) <= side && len <= max_bytes {
        return None;
    }
    let img = messenger_avatar::decode_opaque(bytes).ok()??;
    let jpeg = messenger_avatar::photo_jpeg(&img, side, jpeg_quality);
    let size = messenger_avatar::upright_size(&jpeg)?;
    ((jpeg.len() as u64) < len).then_some((jpeg, size, img))
}

/// `thumb_of` a picture decoded already.
fn thumb_of_decoded(img: &messenger_avatar::Decoded) -> Option<String> {
    THUMB_SIDES
        .into_iter()
        .map(|side| messenger_avatar::preview_jpeg(img, side))
        .find(|j| j.len() <= MAX_THUMB_BYTES)
        .map(|j| B64.encode(j))
}

/// Everything the sending of the photo at `path` at `quality` needs, from
/// one reading of the file and at most one decoding of it: what goes in
/// its place, and the preview of its message. Made smaller as
/// `smaller_photo` says; else the same picture without its metadata
/// (`strip::clean`: a JPEG, PNG, WebP or GIF, whatever its level, up to
/// `MAX_CLEAN_BYTES`); else, clean already or of a format not known here,
/// the file as it is. It reads and decodes: called off the runtime's
/// threads, a few at a time (`PHOTO_SLOTS`).
pub fn for_sending(path: &Path, quality: PhotoQuality) -> ForSending {
    let Some(len) = std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len()) else { return ForSending::default() };
    if len == 0 || len > MAX_CLEAN_BYTES {
        return ForSending::default();
    }
    let Ok(bytes) = std::fs::read(path) else { return ForSending::default() };
    if let Some((jpeg, dim, img)) = smaller_of(&bytes, quality) {
        return ForSending { thumb: thumb_of_decoded(&img), goes: Some(Goes { bytes: jpeg, dim: Some(dim), smaller: true }) };
    }
    let thumb = if len <= messenger_avatar::MAX_INPUT_BYTES as u64 { thumb_of(&bytes) } else { None };
    let goes = match crate::strip::clean(&bytes) {
        crate::strip::Cleaned::Stripped(clean) => Some(Goes { dim: messenger_avatar::upright_size(&clean), bytes: clean, smaller: false }),
        _ => None,
    };
    ForSending { goes, thumb }
}

/// What the page is told of a picked photo before it is sent, at a level
/// (`Ahead::plan`): whether it goes as it is, the bytes of the file picked,
/// the bytes of the file that goes (the same when it goes as it is; else
/// those of the photo made smaller already, exact), and the size of the
/// picture that goes, when it is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PhotoPlan {
    pub as_is: bool,
    /// Bytes of the file picked; 0 when it was not read.
    pub size: u64,
    /// Bytes of the file that goes at this level.
    pub expected: u64,
    pub dim: Option<(u32, u32)>,
}

impl PhotoPlan {
    /// The answer for a file nothing is read of (an empty path, a path the
    /// user did not pick): it goes as it is, its size unknown.
    pub fn unread() -> Self {
        Self { as_is: true, ..Self::default() }
    }
}

/// How many photos `Ahead` keeps made ahead; the oldest goes, with its file.
pub const AHEAD_KEPT: usize = 32;
/// How many files `Ahead` remembers it handed over (`Ahead::made_here`).
const HANDED_KEPT: usize = 256;
/// How many previews `Ahead` keeps of the files it read (`Ahead::thumb_of`);
/// each is at most `MAX_THUMB_BYTES` of JPEG.
const THUMBS_KEPT: usize = 256;

/// Where a module keeps the files it sends from, and how it names them:
/// a folder of its own for each file, `<dir>/<stamp>/<name>` (a chat's
/// `outgoing/`, which its sweep empties of folders nothing names), or
/// files right in it, `<dir>/<n>-<name>` (a channel's folder of copies).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MadeIn {
    Folders(std::path::PathBuf),
    Files(std::path::PathBuf),
}

impl MadeIn {
    fn dir(&self) -> &Path {
        match self {
            Self::Folders(d) | Self::Files(d) => d,
        }
    }

    /// Whether `file` is one this place holds as the app's own: a file of
    /// a folder of its own (`Folders`), or a file right in it (`Files`).
    pub fn holds(&self, file: &Path) -> bool {
        match self {
            Self::Folders(d) => file.parent().and_then(Path::parent) == Some(d.as_path()),
            Self::Files(d) => file.parent() == Some(d.as_path()),
        }
    }

    /// A new file for what goes in place of `source`, never one there is
    /// already: named `<stem>.jpg` for a photo made smaller (`jpeg`), as
    /// the source for the same picture without its metadata. The stem is
    /// the source's (`photo` when it has none); a copy of a channel loses
    /// the time it was made at.
    async fn new_file(&self, source: &Path, jpeg: bool, bytes: &[u8]) -> std::io::Result<std::path::PathBuf> {
        use tokio::io::AsyncWriteExt;
        let own = |name: String| match (self, name.split_once('-')) {
            (Self::Files(_), Some((n, rest))) if !rest.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest.to_string(),
            _ => name,
        };
        let stem = own(source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        let stem = Some(stem).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "photo".into());
        let name = match source.extension().map(|e| e.to_string_lossy().into_owned()).filter(|e| !jpeg && !e.is_empty()) {
            Some(ext) => crate::descriptor::safe_name(&format!("{stem}.{ext}")),
            None => crate::descriptor::safe_name(&format!("{stem}.jpg")),
        };
        tokio::fs::create_dir_all(self.dir()).await?;
        let mut stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        loop {
            let path = match self {
                Self::Folders(d) => {
                    let folder = d.join(format!("{stamp:x}"));
                    match tokio::fs::create_dir(&folder).await {
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                            stamp += 1;
                            continue;
                        }
                        other => other?,
                    }
                    folder.join(&name)
                }
                Self::Files(d) => d.join(format!("{stamp}-{name}")),
            };
            let mut file = match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    stamp += 1;
                    continue;
                }
                other => other?,
            };
            let written = async {
                file.write_all(bytes).await?;
                file.flush().await
            };
            if let Err(e) = written.await {
                drop(file);
                self.remove(&path).await;
                return Err(e);
            }
            return Ok(path);
        }
    }

    /// Removes a photo made into this place, with its folder (`Folders`);
    /// a file this place does not hold stays.
    pub async fn remove(&self, file: &Path) {
        if !self.holds(file) {
            return;
        }
        match self {
            Self::Folders(_) => {
                if let Some(folder) = file.parent() {
                    let _ = tokio::fs::remove_dir_all(folder).await;
                }
            }
            Self::Files(_) => {
                let _ = tokio::fs::remove_file(file).await;
            }
        }
    }
}

/// What `Ahead` made to go in place of a photo: its file, its bytes and
/// the size of its picture, when the file tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub file: std::path::PathBuf,
    pub bytes: u64,
    pub dim: Option<(u32, u32)>,
    /// A JPEG made smaller (`<stem>.jpg`); else the photo itself without
    /// its metadata, under its own name.
    pub smaller: bool,
}

/// What `Ahead::take` hands the sending of a photo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    /// The photo made smaller, or without its metadata: the file is the
    /// sending's from now on.
    Made(Made),
    /// It was found to go as it is at this level (`for_sending` makes
    /// nothing of it): nothing is to be made.
    AsIs,
    /// Nothing was made of it: the sending makes it smaller itself.
    Unknown,
}

/// How a photo made ahead ended.
#[derive(Clone, Debug)]
enum Ended {
    AsIs,
    Made(Made),
    /// Dropped before it was made (forgotten, another version, a sending
    /// that took another way): nothing is known of it.
    Gone,
}

/// A photo by the file picked (its path, its length, the time it last
/// changed), the level, and the place the file made of it is written.
type AheadKey = (std::path::PathBuf, u64, Option<std::time::SystemTime>, PhotoQuality, MadeIn);

/// A file as it is now: its path, its length, the time it last changed.
type FileKey = (std::path::PathBuf, u64, Option<std::time::SystemTime>);

type Done = tokio::sync::watch::Receiver<Option<Ended>>;

struct AheadEntry {
    id: u64,
    key: AheadKey,
    /// `None` while it is being made.
    done: Done,
    /// The word of the task that makes it, held by that task alone: one
    /// dropped (an aborted task) closes `done` without a value.
    tell: std::sync::Weak<tokio::sync::watch::Sender<Option<Ended>>>,
}

impl AheadEntry {
    fn made(&self) -> bool {
        self.done.borrow().is_some()
    }
}

#[derive(Default)]
struct AheadState {
    kept: std::collections::VecDeque<AheadEntry>,
    /// The files handed over to a sending (`take`, `take_ready`).
    handed: std::collections::VecDeque<std::path::PathBuf>,
    /// The previews of files read here, by the file as it was then (a
    /// source, and what was made of it), the newest last.
    thumbs: std::collections::VecDeque<(FileKey, std::sync::Arc<str>)>,
    next: u64,
    /// How many photos were decoded (tests).
    decoded: usize,
    /// The sources in the order they were decoded (tests).
    #[cfg(test)]
    order: Vec<std::path::PathBuf>,
}

/// Photos made ready as soon as they are picked, at the level the
/// composer shows (made smaller, or their metadata taken out when they go
/// as they are: `for_sending`), so that the page tells the exact size that
/// goes and the sending takes that very file instead of making it again.
/// The one decoding of a photo also gives the preview its message carries
/// and its tile shows (`thumb`, `thumb_of`), kept for the file read and
/// for the file made, so that nothing decodes the photo again. The same for
/// chats and channels (`shared`); the place of the files is the caller's
/// (`MadeIn`), and so are the slots a photo is decoded in (`PHOTO_SLOTS`):
/// a photo made ahead waits for its turn with those being sent. One photo
/// at one level is made once: a second question waits for the first.
/// A source changed since is another photo. In memory only, at most
/// `AHEAD_KEPT` made (the oldest made goes with its file; those still being
/// made are bounded by what the user picked): after a restart nothing is
/// remembered, and the files never sent go with the caller's sweep of its
/// folder.
#[derive(Clone, Default)]
pub struct Ahead {
    state: std::sync::Arc<std::sync::Mutex<AheadState>>,
}

impl Ahead {
    /// The one of the process: a chat's and a channel's composer pick the
    /// same files, and their uploads take what was made.
    pub fn shared() -> &'static Ahead {
        static SHARED: std::sync::OnceLock<Ahead> = std::sync::OnceLock::new();
        SHARED.get_or_init(Ahead::default)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, AheadState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The key of the file at `source` as it is now; `None` when it is
    /// not a file that can be read.
    async fn key_of(source: &Path, quality: PhotoQuality, made_in: &MadeIn) -> Option<(AheadKey, u64)> {
        if source.as_os_str().is_empty() {
            return None;
        }
        let meta = tokio::fs::metadata(source).await.ok().filter(|m| m.is_file())?;
        Some(((source.to_path_buf(), meta.len(), meta.modified().ok(), quality, made_in.clone()), meta.len()))
    }

    /// `PhotoPlan` of the photo at `source` at `quality`, made smaller now
    /// into `made_in` (in one of `slots`, off the runtime's threads) unless
    /// it was already or is being made: then that one is waited for. A
    /// file `for_sending` makes nothing of goes as it is; one that only
    /// lost its metadata (Full, a photo within its level) is told with the
    /// size of the file that goes, as one made smaller is. Never
    /// fails: a file that cannot be read, and one dropped while it was
    /// being made (`forget`), are told as nothing read (`unread`, its size
    /// 0). One whose task ended without a word (its runtime went) is made
    /// again, once.
    pub async fn plan(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn, slots: &std::sync::Arc<tokio::sync::Semaphore>) -> PhotoPlan {
        let Some((key, size)) = Self::key_of(source, quality, made_in).await else { return PhotoPlan::unread() };
        let mut ended = None;
        if size > 0 {
            for _ in 0..2 {
                let (id, mut done) = self.entry(key.clone(), slots).await;
                let told = done.wait_for(Option::is_some).await.map(|v| v.clone());
                match told {
                    Ok(v) => {
                        ended = v;
                        break;
                    }
                    Err(_) => self.drop_silent(id).await,
                }
            }
            if ended.is_none() {
                return PhotoPlan::unread();
            }
        }
        match ended {
            Some(Ended::Made(m)) if m.smaller => PhotoPlan { as_is: false, size, expected: m.bytes, dim: m.dim },
            // The same picture, lighter by its metadata alone.
            Some(Ended::Made(m)) => PhotoPlan { as_is: true, size, expected: m.bytes, dim: m.dim },
            Some(Ended::Gone) => PhotoPlan::unread(),
            _ => PhotoPlan { as_is: true, size, expected: size, dim: picture_size(source).await },
        }
    }

    /// The entry `id`, when its task ended without a word: it goes, so that
    /// the next question makes it anew.
    async fn drop_silent(&self, id: u64) {
        let gone = Self::drain(&mut self.state(), |e| e.id == id && !e.made());
        Self::remove_all(gone).await;
    }

    /// The entry of `key` and its id, started now when there is none.
    /// Another version of the same file at the same level goes, with its
    /// file.
    async fn entry(&self, key: AheadKey, slots: &std::sync::Arc<tokio::sync::Semaphore>) -> (u64, Done) {
        let (id, rx, gone) = {
            let mut state = self.state();
            if let Some(e) = state.kept.iter().find(|e| e.key == key) {
                return (e.id, e.done.clone());
            }
            let stale = |k: &AheadKey| k.0 == key.0 && k.3 == key.3 && k.4 == key.4;
            let gone = Self::drain(&mut state, |e| stale(&e.key));
            let tx = std::sync::Arc::new(tokio::sync::watch::channel(None).0);
            let rx = tx.subscribe();
            let id = state.next;
            state.next += 1;
            state.kept.push_back(AheadEntry { id, key: key.clone(), done: rx.clone(), tell: std::sync::Arc::downgrade(&tx) });
            tokio::spawn(self.clone().make(id, key, slots.clone(), tx));
            (id, rx, gone)
        };
        Self::remove_all(gone).await;
        (id, rx)
    }

    /// The oldest made beyond `AHEAD_KEPT` (with `more` about to be made),
    /// but `keep`, go out of `state`: their files. One still being made is
    /// never one of them.
    fn bound(state: &mut AheadState, keep: Option<u64>, more: usize) -> Vec<(MadeIn, std::path::PathBuf)> {
        let mut over = (state.kept.iter().filter(|e| e.made()).count() + more).saturating_sub(AHEAD_KEPT);
        Self::drain(state, |e| {
            let goes = over > 0 && e.made() && Some(e.id) != keep;
            over -= usize::from(goes);
            goes
        })
    }

    /// Makes the photo of entry `id`, and tells it. One dropped while it
    /// waits for its slot leaves the queue at once and is never decoded; a
    /// file made for an entry dropped meanwhile is removed.
    async fn make(self, id: u64, key: AheadKey, slots: std::sync::Arc<tokio::sync::Semaphore>, tx: std::sync::Arc<tokio::sync::watch::Sender<Option<Ended>>>) {
        let (source, _, _, quality, made_in) = key;
        let mut dropped = tx.subscribe();
        let ended = async {
            let slot = tokio::select! {
                slot = slots.acquire_owned() => slot,
                _ = dropped.wait_for(Option::is_some) => return Ended::Gone,
            };
            let Ok(_slot) = slot else { return Ended::AsIs };
            {
                let mut state = self.state();
                if !state.kept.iter().any(|e| e.id == id) {
                    return Ended::Gone;
                }
                state.decoded += 1;
                #[cfg(test)]
                state.order.push(source.clone());
            }
            match self.read(&source, quality, &made_in).await {
                Some(made) => Ended::Made(made),
                None => Ended::AsIs,
            }
        }
        .await;
        // The oldest made beyond the bound go first, their files too, before
        // this one is told: whoever hears it finds the bound kept.
        let over = {
            let mut state = self.state();
            let more = matches!(ended, Ended::Made(_)) && state.kept.iter().any(|e| e.id == id);
            Self::bound(&mut state, Some(id), usize::from(more))
        };
        Self::remove_all(over).await;
        // Told under the lock: whoever drops the entry either sees it being
        // made (tells it gone, and this removes the file) or made (and
        // removes the file itself).
        let kept = {
            let state = self.state();
            let kept = state.kept.iter().any(|e| e.id == id);
            if kept {
                tx.send_replace(Some(ended.clone()));
            } else {
                tx.send_if_modified(|v| v.is_none() && v.replace(Ended::Gone).is_none());
            }
            kept
        };
        if let (false, Ended::Made(m)) = (kept, &ended) {
            made_in.remove(&m.file).await;
        }
    }

    /// `for_sending` of `source`, off the runtime's threads: what goes in
    /// its place written into `made_in` (`None`: it goes as it is, also
    /// when the file could not be written), and its preview kept for the
    /// source and for the file made. The caller holds a slot.
    async fn read(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn) -> Option<Made> {
        let from = source.to_path_buf();
        let before = Self::file_key(source).await;
        let read = tokio::task::spawn_blocking(move || for_sending(&from, quality)).await.unwrap_or_default();
        let thumb: Option<std::sync::Arc<str>> = read.thumb.map(Into::into);
        if let (Some(key), Some(thumb)) = (before, &thumb) {
            self.keep_thumb(key, thumb.clone());
        }
        let goes = read.goes?;
        let file = made_in.new_file(source, goes.smaller, &goes.bytes).await.ok()?;
        if let (Some(key), Some(thumb)) = (Self::file_key(&file).await, thumb) {
            self.keep_thumb(key, thumb);
        }
        Some(Made { file, bytes: goes.bytes.len() as u64, dim: goes.dim, smaller: goes.smaller })
    }

    /// What goes in place of `source` at `quality`, made now into
    /// `made_in` for a sending that found nothing made ahead (`take` said
    /// `Unknown`): the file is the sending's (`made_here`). `None`: the
    /// source goes as it is. The caller holds a slot.
    pub async fn make_now(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn) -> Option<Made> {
        self.state().decoded += 1;
        let made = self.read(source, quality, made_in).await?;
        self.handed(&made.file);
        Some(made)
    }

    async fn file_key(file: &Path) -> Option<FileKey> {
        let meta = tokio::fs::metadata(file).await.ok().filter(|m| m.is_file())?;
        Some((file.to_path_buf(), meta.len(), meta.modified().ok()))
    }

    fn keep_thumb(&self, key: FileKey, thumb: std::sync::Arc<str>) {
        let mut state = self.state();
        state.thumbs.retain(|(k, _)| k.0 != key.0);
        if state.thumbs.len() >= THUMBS_KEPT {
            state.thumbs.pop_front();
        }
        state.thumbs.push_back((key, thumb));
    }

    /// The preview of `file` as it is now, when it was read here (a photo
    /// picked, or what was made of one): nothing is decoded.
    pub async fn thumb_of(&self, file: &Path) -> Option<String> {
        let key = Self::file_key(file).await?;
        self.state().thumbs.iter().find(|(k, _)| *k == key).map(|(_, t)| t.to_string())
    }

    /// The preview of `file` for its message: the one kept (`thumb_of`),
    /// else made now from the file (`thumb_of_file`) in one of `slots`,
    /// off the runtime's threads, and kept. A burst of pictures is
    /// decoded a few at a time, never all at once.
    pub async fn thumb_for(&self, file: &Path, slots: &std::sync::Arc<tokio::sync::Semaphore>) -> Option<String> {
        if let Some(thumb) = self.thumb_of(file).await {
            return Some(thumb);
        }
        let _slot = slots.clone().acquire_owned().await.ok()?;
        // Made while this one waited for its slot.
        if let Some(thumb) = self.thumb_of(file).await {
            return Some(thumb);
        }
        let key = Self::file_key(file).await?;
        let from = file.to_path_buf();
        let thumb = tokio::task::spawn_blocking(move || thumb_of_file(&from)).await.ok().flatten()?;
        self.keep_thumb(key, thumb.as_str().into());
        Some(thumb)
    }

    /// The preview of the picked photo at `source`, for its tile: the
    /// photo is made ready at `quality` first (`plan`: once, in its turn),
    /// which reads the preview with it; then the one kept. `None` for what
    /// does not decode.
    pub async fn thumb(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn, slots: &std::sync::Arc<tokio::sync::Semaphore>) -> Option<String> {
        if let Some(thumb) = self.thumb_of(source).await {
            return Some(thumb);
        }
        self.plan(source, quality, made_in, slots).await;
        self.thumb_of(source).await
    }

    /// The entries `gone` says, out of `state`: the files of those made;
    /// one still being made is told it is gone.
    fn drain(state: &mut AheadState, gone: impl FnMut(&AheadEntry) -> bool) -> Vec<(MadeIn, std::path::PathBuf)> {
        let mut gone = gone;
        let mut files = Vec::new();
        state.kept.retain(|e| {
            if !gone(e) {
                return true;
            }
            files.extend(Self::made_of(e));
            if let Some(tx) = e.tell.upgrade() {
                tx.send_if_modified(|v| v.is_none() && v.replace(Ended::Gone).is_none());
            }
            false
        });
        files
    }

    /// The file of an entry made; one still being made removes its own.
    fn made_of(e: &AheadEntry) -> Option<(MadeIn, std::path::PathBuf)> {
        match &*e.done.borrow() {
            Some(Ended::Made(m)) => Some((e.key.4.clone(), m.file.clone())),
            _ => None,
        }
    }

    async fn remove_all(files: Vec<(MadeIn, std::path::PathBuf)>) {
        for (made_in, file) in files {
            made_in.remove(&file).await;
        }
    }

    /// Everything made, or being made, of `source` in `made_in` that was
    /// not handed over goes, its files too: the photo goes in another way,
    /// or not at all. One waiting for its slot is never decoded, and a
    /// question waiting for it is told nothing (`unread`).
    pub async fn forget(&self, source: &Path, made_in: &MadeIn) {
        let gone = Self::drain(&mut self.state(), |e| e.key.0 == source && e.key.4 == *made_in);
        Self::remove_all(gone).await;
    }

    /// The photo made of `source` at `quality` in `made_in` for its
    /// sending, waited for while it is being made: the file is the
    /// sending's from now on (`made_here`). Whatever else was made of
    /// `source` there (another level, an older version) goes with its
    /// file, as the source is about to go. One dropped while it was waited
    /// for, or whose task ended without a word, is `Unknown`.
    pub async fn take(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn) -> Taken {
        let found = match Self::key_of(source, quality, made_in).await {
            Some((key, _)) => self.state().kept.iter().find(|e| e.key == key).map(|e| (e.id, e.done.clone())),
            None => None,
        };
        let Some((id, mut done)) = found else {
            self.forget(source, made_in).await;
            return Taken::Unknown;
        };
        let ended = done.wait_for(Option::is_some).await.ok().and_then(|v| v.clone());
        let (ours, gone) = {
            let mut state = self.state();
            let ours = state.kept.iter().any(|e| e.id == id);
            let gone = Self::drain(&mut state, |e| e.key.0 == source && e.key.4 == *made_in && (e.id != id || ended.is_none()));
            state.kept.retain(|e| e.id != id);
            (ours, gone)
        };
        Self::remove_all(gone).await;
        match ended {
            // Another sending took it, or it was dropped.
            _ if !ours => Taken::Unknown,
            Some(Ended::AsIs) => Taken::AsIs,
            Some(Ended::Made(m)) if tokio::fs::metadata(&m.file).await.is_ok_and(|f| f.is_file()) => {
                self.handed(&m.file);
                Taken::Made(m)
            }
            _ => Taken::Unknown,
        }
    }

    /// `take` of a photo made already, never waited for: `None` while it
    /// is being made or when it goes as it is (the entries stay for
    /// `take`), and when nothing was made of it at this level: then what
    /// was made of it at another one goes at once, as the photo is about
    /// to go at this one.
    pub async fn take_ready(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn) -> Option<Made> {
        let (key, _) = Self::key_of(source, quality, made_in).await?;
        let found = {
            let state = self.state();
            state.kept.iter().find(|e| e.key == key).map(|e| match &*e.done.borrow() {
                Some(Ended::Made(m)) => Some(m.clone()),
                _ => None,
            })
        };
        let Some(ready) = found else {
            self.forget(source, made_in).await;
            return None;
        };
        let made = ready?;
        if !tokio::fs::metadata(&made.file).await.is_ok_and(|f| f.is_file()) {
            return None;
        }
        match self.take(source, quality, made_in).await {
            Taken::Made(m) => Some(m),
            _ => None,
        }
    }

    /// A photo `take` handed over given back unsent (its sending was paused
    /// while it was being prepared): the next `take` hands it over again.
    pub async fn put_back(&self, source: &Path, quality: PhotoQuality, made_in: &MadeIn, made: Made) {
        let Some((key, _)) = Self::key_of(source, quality, made_in).await else {
            made_in.remove(&made.file).await;
            return;
        };
        let gone = {
            let mut state = self.state();
            state.handed.retain(|f| *f != made.file);
            let mut gone = Self::drain(&mut state, |e| e.key == key);
            let (_, rx) = tokio::sync::watch::channel(Some(Ended::Made(made)));
            let id = state.next;
            state.next += 1;
            state.kept.push_back(AheadEntry { id, key, done: rx, tell: std::sync::Weak::new() });
            gone.extend(Self::bound(&mut state, Some(id), 0));
            gone
        };
        Self::remove_all(gone).await;
    }

    fn handed(&self, file: &Path) {
        let mut state = self.state();
        if state.handed.len() >= HANDED_KEPT {
            state.handed.pop_front();
        }
        state.handed.push_back(file.to_path_buf());
    }

    /// Whether anything is made, or being made, of `source`.
    pub fn planned(&self, source: &Path) -> bool {
        self.state().kept.iter().any(|e| e.key.0 == source)
    }

    /// Whether `file` is a photo this keeper made and handed over to a
    /// sending: it is made smaller already, and is never made so again.
    pub fn made_here(&self, file: &Path) -> bool {
        self.state().handed.iter().any(|f| f == file)
    }

    #[cfg(test)]
    fn decoded(&self) -> usize {
        self.state().decoded
    }

    #[cfg(test)]
    fn kept(&self) -> usize {
        self.state().kept.len()
    }

    #[cfg(test)]
    fn order(&self) -> Vec<std::path::PathBuf> {
        self.state().order.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEVELS: [PhotoQuality; 3] = [PhotoQuality::Sd, PhotoQuality::Hd, PhotoQuality::Full];

    /// Pixels of noise (RGBA, opaque), which no JPEG makes small, or of a
    /// smooth gradient, which any JPEG makes small.
    fn pixels(w: u32, h: u32, noise: bool) -> Vec<u8> {
        let mut x: u32 = 0x9E37_79B9;
        (0..w * h)
            .flat_map(|i| {
                if !noise {
                    let (px, py) = (i % w, i / w);
                    return [(px * 255 / w) as u8, (py * 255 / h) as u8, 128, 255];
                }
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                [x as u8, (x >> 8) as u8, (x >> 16) as u8, 255]
            })
            .collect()
    }

    /// A camera's JPEG of `w` by `h` (no alpha, quality 95).
    fn camera_jpeg(w: u32, h: u32, noise: bool) -> Vec<u8> {
        let png = messenger_avatar::png_of_rgba(w, h, &pixels(w, h, noise)).unwrap();
        messenger_avatar::photo_jpeg(&messenger_avatar::decode(&png).unwrap(), w.max(h), 95)
    }

    fn written(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The same photo made smaller twice is the same file, byte for byte,
    /// at every level: nothing of the time or the run goes into it, so the
    /// same picture sent again is found by its hash and goes as the chunks
    /// of the first (`reuse`).
    #[test]
    fn the_same_photo_made_smaller_twice_is_the_same_file() {
        let (w, h) = (2700u32, 1800u32);
        let photo = camera_jpeg(w, h, true);
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (written(&dir, "a.jpg", &photo), written(&dir, "b.jpg", &photo));
        for q in [PhotoQuality::Sd, PhotoQuality::Hd] {
            let (first, _) = smaller_photo(&a, q).expect("made smaller");
            assert_eq!(smaller_photo(&a, q).map(|(j, _)| j), Some(first.clone()), "{q:?} again");
            assert_eq!(smaller_photo(&b, q).map(|(j, _)| j), Some(first), "{q:?}: the same picture under another name");
        }
    }

    /// A large photo: SD makes it 1280 on its longer side, HD 2560, each a
    /// file smaller than the photo, HD larger than SD; Full leaves it.
    #[test]
    fn each_level_makes_a_large_photo_its_own_size() {
        let (w, h) = (2700u32, 1800u32);
        let photo = camera_jpeg(w, h, true);
        let dir = tempfile::tempdir().unwrap();
        let path = written(&dir, "big.jpg", &photo);
        let (sd, sd_size) = smaller_photo(&path, PhotoQuality::Sd).expect("SD made smaller");
        assert_eq!(sd_size, (PHOTO_SIDE, 853), "1280 by 1800·1280/2700 rounded");
        assert!((sd.len() as u64) < photo.len() as u64);
        let (hd, hd_size) = smaller_photo(&path, PhotoQuality::Hd).expect("HD made smaller");
        assert_eq!(hd_size, (PHOTO_HD_SIDE, 1707), "2560 by 1800·2560/2700 rounded");
        assert!((hd.len() as u64) < photo.len() as u64);
        assert!(hd.len() > sd.len(), "HD is the sharper and the larger");
        assert_eq!(smaller_photo(&path, PhotoQuality::Full), None, "Full: the file as it is");
    }

    /// A photo within a level's side and file goes as it is at that
    /// level: a small one at every level, one of 2000 on its side (a
    /// small file) in HD while SD makes it smaller.
    #[test]
    fn a_photo_within_a_levels_bounds_goes_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let small = written(&dir, "small.jpg", &camera_jpeg(800, 600, false));
        for q in LEVELS {
            assert_eq!(smaller_photo(&small, q), None, "{q:?}");
        }
        let mid = written(&dir, "mid.jpg", &camera_jpeg(2000, 1500, false));
        assert!(std::fs::metadata(&mid).unwrap().len() <= PHOTO_HD_MAX_BYTES);
        assert_eq!(smaller_photo(&mid, PhotoQuality::Hd), None, "within HD");
        assert_eq!(smaller_photo(&mid, PhotoQuality::Sd).map(|(_, s)| s), Some((PHOTO_SIDE, 960)));
    }

    /// A photo between 1280 and 2560 on its side whose file is over HD's
    /// largest file is written again in HD at its own size: never larger.
    #[test]
    fn hd_never_enlarges_a_photo() {
        let (w, h) = (2000u32, 1500u32);
        let photo = camera_jpeg(w, h, true);
        assert!(photo.len() as u64 > PHOTO_HD_MAX_BYTES, "the fixture is over HD's file: {}", photo.len());
        let dir = tempfile::tempdir().unwrap();
        let path = written(&dir, "mid.jpg", &photo);
        let (hd, size) = smaller_photo(&path, PhotoQuality::Hd).expect("HD made it smaller");
        assert_eq!(size, (w, h), "not enlarged, not made smaller in its sides");
        assert!((hd.len() as u64) < photo.len() as u64);
    }

    /// A picture with a pixel that can be seen through goes as it is at
    /// every level: a JPEG would lose what is behind it. One saved with an
    /// alpha channel whose every pixel is opaque (an editor's PNG, a
    /// screenshot) is a photo: made smaller at SD and HD like a camera's.
    #[test]
    fn a_picture_with_alpha_goes_as_it_is_only_when_a_pixel_is_see_through() {
        let (w, h) = (2700u32, 1800u32);
        let dir = tempfile::tempdir().unwrap();
        let mut rgba = pixels(w, h, true);
        let opaque = written(&dir, "opaque.png", &messenger_avatar::png_of_rgba(w, h, &rgba).unwrap());
        let picked = std::fs::metadata(&opaque).unwrap().len();
        for (q, dim) in [(PhotoQuality::Sd, (PHOTO_SIDE, 853)), (PhotoQuality::Hd, (PHOTO_HD_SIDE, 1707))] {
            let (jpeg, size) = smaller_photo(&opaque, q).unwrap_or_else(|| panic!("{q:?}: every pixel opaque, made smaller"));
            assert_eq!(size, dim, "{q:?}");
            assert!((jpeg.len() as u64) < picked, "{q:?}");
        }
        assert_eq!(smaller_photo(&opaque, PhotoQuality::Full), None);
        let last = rgba.len() - 1;
        rgba[last] = 0;
        let one = written(&dir, "one.png", &messenger_avatar::png_of_rgba(w, h, &rgba).unwrap());
        for q in LEVELS {
            assert_eq!(smaller_photo(&one, q), None, "{q:?}: one pixel clear");
        }
    }

    /// The plan of a PNG with an alpha channel whose every pixel is opaque
    /// says it is made smaller, at the exact size of the file that goes; one
    /// with a clear pixel goes as it is, its own size.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_plan_of_an_opaque_png_with_alpha_is_the_file_made() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let mut rgba = pixels(2700, 1800, true);
        let opaque = written(&dir, "Screenshot.png", &messenger_avatar::png_of_rgba(2700, 1800, &rgba).unwrap());
        rgba[3] = 0;
        let clear = written(&dir, "clear.png", &messenger_avatar::png_of_rgba(2700, 1800, &rgba).unwrap());
        for q in [PhotoQuality::Sd, PhotoQuality::Hd] {
            let (jpeg, dim) = smaller_photo(&opaque, q).unwrap();
            let size = std::fs::metadata(&opaque).unwrap().len();
            assert_eq!(ahead.plan(&opaque, q, &out, &slots()).await, PhotoPlan { as_is: false, size, expected: jpeg.len() as u64, dim: Some(dim) }, "{q:?}");
            let Taken::Made(made) = ahead.take(&opaque, q, &out).await else { panic!("{q:?}: made") };
            assert_eq!(std::fs::read(&made.file).unwrap(), jpeg, "{q:?}: the file the plan told of");
            let size = std::fs::metadata(&clear).unwrap().len();
            assert_eq!(ahead.plan(&clear, q, &out, &slots()).await, PhotoPlan { as_is: true, size, expected: size, dim: Some((2700, 1800)) }, "{q:?}");
        }
    }

    fn slots() -> std::sync::Arc<tokio::sync::Semaphore> {
        std::sync::Arc::new(tokio::sync::Semaphore::new(PHOTO_SLOTS))
    }

    /// What a camera writes into its file besides the picture: where and
    /// when it was taken, with what.
    const SHOT: &[u8] = b"N 48 51 30 E 2 17 40 2021:03:01 10:00:00 VeydanCam QA-48";

    /// `jpeg` as a camera's file: an EXIF block (`SHOT` among its bytes)
    /// that says `orientation`, right after the start of the file.
    fn shot(jpeg: &[u8], orientation: u16) -> Vec<u8> {
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
        tiff.extend(orientation.to_be_bytes());
        tiff.extend([0, 0, 0, 0, 0, 0]);
        tiff.extend(SHOT);
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
        out.extend(b"Exif\0\0");
        out.extend(tiff);
        out.extend(&jpeg[2..]);
        out
    }

    fn holds(bytes: &[u8], what: &[u8]) -> bool {
        bytes.windows(what.len()).any(|w| w == what)
    }

    /// A photo that goes as it is goes without what its file tells of the
    /// shot: at Full, and within its level, the same picture is written
    /// beside under its own name, turned as the camera held it, and that
    /// file goes; the user's file is never touched. Made smaller, nothing
    /// of the source survives either.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_photo_goes_without_its_metadata_at_every_level() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let source = shot(&camera_jpeg(2700, 1800, true), 6);
        assert!(holds(&source, SHOT));
        let big = written(&dir, "IMG_0001.jpg", &source);
        let size = source.len() as u64;
        let upright = messenger_avatar::decode(&source).unwrap();

        let plan = ahead.plan(&big, PhotoQuality::Full, &out, &slots()).await;
        assert!(plan.as_is, "Full: the same picture");
        assert_eq!((plan.size, plan.dim), (size, Some((1800, 2700))));
        assert!(plan.expected < size, "lighter by its metadata: {} of {size}", plan.expected);
        let Taken::Made(made) = ahead.take(&big, PhotoQuality::Full, &out).await else { panic!("Full: the cleaned file is made") };
        assert!(!made.smaller);
        assert_eq!(made.file.file_name().unwrap(), "IMG_0001.jpg", "under its own name");
        assert_ne!(made.file, big);
        let clean = std::fs::read(&made.file).unwrap();
        assert_eq!(clean.len() as u64, plan.expected);
        assert!(!holds(&clean, SHOT), "nothing of the shot");
        let shown = messenger_avatar::decode(&clean).unwrap();
        assert_eq!((shown.width(), shown.height()), (upright.width(), upright.height()), "turned as the camera held it");
        assert_eq!(std::fs::read(&big).unwrap(), source, "the user's file is as it was");

        // Within its level: not made smaller, cleaned all the same.
        let small = written(&dir, "small.jpg", &shot(&camera_jpeg(800, 600, false), 1));
        let Taken::Made(made) = ({
            ahead.plan(&small, PhotoQuality::Sd, &out, &slots()).await;
            ahead.take(&small, PhotoQuality::Sd, &out).await
        }) else {
            panic!("within the level: the cleaned file is made")
        };
        assert!(!made.smaller && !holds(&std::fs::read(&made.file).unwrap(), SHOT));
        assert_eq!(made.dim, Some((800, 600)));

        // Made smaller: from the pixels alone.
        let sd = for_sending(&big, PhotoQuality::Sd).goes.unwrap();
        assert!(sd.smaller && !holds(&sd.bytes, SHOT));
        assert_eq!(sd.dim, Some((853, 1280)), "upright");

        // What is clean already, and what is no picture, go as they are.
        let cleaned = written(&dir, "clean.jpg", &clean);
        assert_eq!(for_sending(&cleaned, PhotoQuality::Full).goes, None);
        let notes = written(&dir, "notes.jpg", &[7u8; 3000]);
        assert_eq!(for_sending(&notes, PhotoQuality::Full), ForSending::default());
    }

    /// The one reading of a photo gives the preview of its message too:
    /// kept for the file picked and for the file made of it, so the tile
    /// of the composer and the sending decode nothing again; a file never
    /// read here is decoded once, in a slot.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_preview_comes_with_the_photo_and_is_never_decoded_again() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let big = written(&dir, "big.jpg", &camera_jpeg(2700, 1800, true));
        assert_eq!(ahead.thumb_of(&big).await, None, "nothing read yet");

        let thumb = ahead.thumb(&big, PhotoQuality::Sd, &out, &slots()).await.expect("a preview");
        assert!(B64.decode(&thumb).unwrap().len() <= MAX_THUMB_BYTES);
        assert_eq!(ahead.decoded(), 1);
        assert_eq!(ahead.thumb(&big, PhotoQuality::Sd, &out, &slots()).await, Some(thumb.clone()));
        let Taken::Made(made) = ahead.take(&big, PhotoQuality::Sd, &out).await else { panic!("made") };
        // The file that goes has it: its sending decodes nothing. No slot is free here.
        let none = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        assert_eq!(ahead.thumb_for(&made.file, &none).await, Some(thumb.clone()));
        assert_eq!(ahead.decoded(), 1);

        // Full: no file is made of a clean photo, its preview is read all the same.
        let other = written(&dir, "other.jpg", &camera_jpeg(1500, 1000, false));
        assert!(ahead.thumb(&other, PhotoQuality::Full, &out, &slots()).await.is_some());
        assert_eq!(ahead.take(&other, PhotoQuality::Full, &out).await, Taken::AsIs);
        assert!(ahead.thumb_for(&other, &none).await.is_some(), "kept for the file that goes: the source itself");

        // A file never read here: once, in a slot; a changed file is another file.
        let late = written(&dir, "late.jpg", &camera_jpeg(900, 600, false));
        let first = ahead.thumb_for(&late, &slots()).await.expect("decoded in a slot");
        assert_eq!(ahead.thumb_for(&late, &none).await, Some(first));
        std::fs::write(&late, camera_jpeg(600, 900, true)).unwrap();
        assert_eq!(ahead.thumb_of(&late).await, None, "the file changed");
        assert_eq!(ahead.thumb_for(&dir.path().join("notes.txt"), &slots()).await, None);
    }

    /// Lets the keeper's tasks run until `ready` holds.
    async fn until(ready: impl Fn() -> bool) {
        while !ready() {
            tokio::task::yield_now().await;
        }
    }

    /// The plan of a large photo is exact: what it says is the file made,
    /// byte for byte what `smaller_photo` gives, in a folder of its own of
    /// the caller's place; asked again, nothing is decoded again.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_plan_of_a_large_photo_is_the_file_made() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "IMG_1.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let plan = ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await;
        let (jpeg, dim) = smaller_photo(&photo, PhotoQuality::Sd).unwrap();
        assert_eq!(plan, PhotoPlan { as_is: false, size: std::fs::metadata(&photo).unwrap().len(), expected: jpeg.len() as u64, dim: Some(dim) });
        assert_eq!(ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await, plan);
        assert_eq!(ahead.decoded(), 1);
        let Taken::Made(made) = ahead.take(&photo, PhotoQuality::Sd, &out).await else { panic!("made") };
        assert_eq!(std::fs::read(&made.file).unwrap(), jpeg);
        assert!(out.holds(&made.file) && made.file.file_name().unwrap() == "IMG_1.jpg", "{:?}", made.file);
        assert!(ahead.made_here(&made.file) && !ahead.made_here(&photo));
        assert_eq!(ahead.kept(), 0, "handed over, forgotten");
        assert_eq!(ahead.take(&photo, PhotoQuality::Sd, &out).await, Taken::Unknown);
    }

    /// Full, a photo within the level, a picture with alpha and a file
    /// that is no picture go as they are when their files tell nothing of
    /// the shot: their own size; what cannot be read is told as nothing
    /// read. `take` of one found as it is says so, at Full too.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_goes_as_it_is_is_told_by_its_own_size() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let big = written(&dir, "big.jpg", &camera_jpeg(2700, 1800, true));
        let small = written(&dir, "small.jpg", &camera_jpeg(800, 600, false));
        let alpha = written(&dir, "alpha.png", &messenger_avatar::png_of_rgba(1600, 1200, &pixels(1600, 1200, true).iter().enumerate().map(|(i, b)| if i % 4 == 3 { 100 } else { *b }).collect::<Vec<_>>()).unwrap());
        let notes = written(&dir, "notes.txt", &[7u8; 3000]);
        for (file, quality, dim) in [
            (&big, PhotoQuality::Full, Some((2700, 1800))),
            (&small, PhotoQuality::Sd, Some((800, 600))),
            (&alpha, PhotoQuality::Sd, Some((1600, 1200))),
            (&notes, PhotoQuality::Hd, None),
        ] {
            let size = std::fs::metadata(file).unwrap().len();
            let plan = ahead.plan(file, quality, &out, &slots()).await;
            assert_eq!(plan, PhotoPlan { as_is: true, size, expected: size, dim }, "{file:?}");
        }
        assert_eq!(ahead.take(&small, PhotoQuality::Sd, &out).await, Taken::AsIs);
        assert_eq!(ahead.take(&big, PhotoQuality::Full, &out).await, Taken::AsIs, "Full: a clean file goes as it is");
        assert_eq!(ahead.plan(&dir.path().join("none.jpg"), PhotoQuality::Sd, &out, &slots()).await, PhotoPlan::unread());
        assert_eq!(ahead.plan(Path::new(""), PhotoQuality::Sd, &out, &slots()).await, PhotoPlan::unread());
        assert!(!dir.path().join("outgoing").exists() || std::fs::read_dir(dir.path().join("outgoing")).unwrap().count() == 0);
    }

    /// Two questions of one photo at one level at once decode it once.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_plans_of_one_photo_decode_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let slots = slots();
        let (a, b) = tokio::join!(ahead.plan(&photo, PhotoQuality::Hd, &out, &slots), ahead.plan(&photo, PhotoQuality::Hd, &out, &slots));
        assert_eq!(a, b);
        assert!(!a.as_is);
        assert_eq!(ahead.decoded(), 1);
        assert_eq!(std::fs::read_dir(dir.path().join("outgoing")).unwrap().count(), 1, "one file made");
    }

    /// `take` of a photo still being made waits for it, and the sending
    /// gets that file: nothing is decoded twice. Before it is made,
    /// `take_ready` has nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn take_waits_for_the_photo_being_made() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let held = slots.clone().acquire_owned().await.unwrap();
        let plan = tokio::spawn({
            let (ahead, photo, out, slots) = (ahead.clone(), photo.clone(), out.clone(), slots.clone());
            async move { ahead.plan(&photo, PhotoQuality::Sd, &out, &slots).await }
        });
        until(|| ahead.kept() == 1).await;
        assert_eq!(ahead.take_ready(&photo, PhotoQuality::Sd, &out).await, None, "still waiting for its slot");
        let take = tokio::spawn({
            let (ahead, photo, out) = (ahead.clone(), photo.clone(), out.clone());
            async move { ahead.take(&photo, PhotoQuality::Sd, &out).await }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!take.is_finished(), "waits for the photo");
        drop(held);
        let Taken::Made(made) = take.await.unwrap() else { panic!("made") };
        let plan = plan.await.unwrap();
        assert_eq!(plan.expected, made.bytes);
        assert_eq!(std::fs::metadata(&made.file).unwrap().len(), made.bytes);
        assert_eq!(ahead.decoded(), 1);
    }

    /// `take_ready` hands over a photo made, at once; a photo given back
    /// unsent is handed over again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_photo_made_is_taken_at_once_and_may_be_given_back() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let plan = ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await;
        let made = ahead.take_ready(&photo, PhotoQuality::Sd, &out).await.expect("made already");
        assert_eq!(made.bytes, plan.expected);
        assert_eq!(ahead.take_ready(&photo, PhotoQuality::Sd, &out).await, None, "handed over once");
        ahead.put_back(&photo, PhotoQuality::Sd, &out, made.clone()).await;
        assert!(!ahead.made_here(&made.file));
        assert_eq!(ahead.take(&photo, PhotoQuality::Sd, &out).await, Taken::Made(made.clone()));
        assert!(ahead.made_here(&made.file));
        assert_eq!(ahead.decoded(), 1);
    }

    /// A source changed since its plan is another photo: planned anew, and
    /// what was made of it before goes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_changed_source_is_planned_anew() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let first = ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await;
        std::fs::write(&photo, camera_jpeg(2000, 2000, true)).unwrap();
        let second = ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await;
        assert_eq!(ahead.decoded(), 2);
        assert_eq!(second.dim, Some((PHOTO_SIDE, PHOTO_SIDE)));
        assert_ne!(first.dim, second.dim);
        assert_eq!(ahead.kept(), 1);
        assert_eq!(std::fs::read_dir(dir.path().join("outgoing")).unwrap().count(), 1, "the first file went");
    }

    /// At most `AHEAD_KEPT` photos are kept: the oldest goes with its file.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_oldest_photo_made_goes_with_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let wide = camera_jpeg(1600, 40, true);
        let mut files = Vec::new();
        for i in 0..=AHEAD_KEPT {
            let photo = written(&dir, &format!("p{i}.jpg"), &wide);
            assert!(!ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await.as_is, "{i}");
            files.push(photo);
        }
        assert_eq!(ahead.kept(), AHEAD_KEPT);
        assert_eq!(std::fs::read_dir(dir.path().join("outgoing")).unwrap().count(), AHEAD_KEPT, "the first file went");
        assert_eq!(ahead.take(&files[0], PhotoQuality::Sd, &out).await, Taken::Unknown);
        assert!(matches!(ahead.take(&files[1], PhotoQuality::Sd, &out).await, Taken::Made(_)));
    }

    /// Plans of a photo each, started at once with `slots` held, each on
    /// its own task, once every one of them waits.
    async fn plans_waiting(ahead: &Ahead, files: &[std::path::PathBuf], out: &MadeIn, slots: &std::sync::Arc<tokio::sync::Semaphore>) -> Vec<tokio::task::JoinHandle<PhotoPlan>> {
        let plans: Vec<_> = files
            .iter()
            .map(|f| {
                let (ahead, f, out, slots) = (ahead.clone(), f.clone(), out.clone(), slots.clone());
                tokio::spawn(async move { ahead.plan(&f, PhotoQuality::Sd, &out, &slots).await })
            })
            .collect();
        until(|| ahead.kept() == files.len()).await;
        plans
    }

    /// More photos picked at once than `AHEAD_KEPT`, all waiting for their
    /// slot: none is dropped while it waits, and every plan says its exact
    /// size; once made, the oldest made beyond the bound go.
    #[tokio::test(flavor = "multi_thread")]
    async fn photos_waiting_for_their_slot_are_never_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let wide = camera_jpeg(1600, 40, true);
        let files: Vec<_> = (0..AHEAD_KEPT + 3).map(|i| written(&dir, &format!("p{i}.jpg"), &wide)).collect();
        let expected = smaller_photo(&files[0], PhotoQuality::Sd).unwrap().0.len() as u64;
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let held = slots.clone().acquire_owned().await.unwrap();
        let plans = plans_waiting(&ahead, &files, &out, &slots).await;
        drop(held);
        for (i, plan) in plans.into_iter().enumerate() {
            let plan = plan.await.unwrap();
            assert_eq!((plan.as_is, plan.expected), (false, expected), "{i}");
        }
        assert_eq!(ahead.decoded(), files.len());
        assert_eq!(ahead.kept(), AHEAD_KEPT);
        assert_eq!(std::fs::read_dir(dir.path().join("outgoing")).unwrap().count(), AHEAD_KEPT);
    }

    /// Photos forgotten while they wait for their slot cost nothing when
    /// their turn comes: the one still wanted is the only one decoded, and
    /// the questions about the others are told nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn photos_forgotten_while_they_wait_are_never_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let wide = camera_jpeg(1600, 40, true);
        let files: Vec<_> = (0..11).map(|i| written(&dir, &format!("p{i}.jpg"), &wide)).collect();
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let held = slots.clone().acquire_owned().await.unwrap();
        let plans = plans_waiting(&ahead, &files, &out, &slots).await;
        for f in &files[..10] {
            ahead.forget(f, &out).await;
        }
        drop(held);
        let mut answers = Vec::new();
        for plan in plans {
            answers.push(plan.await.unwrap());
        }
        assert!(answers[..10].iter().all(|a| *a == PhotoPlan::unread()), "{answers:?}");
        assert!(!answers[10].as_is);
        assert_eq!(ahead.order(), vec![files[10].clone()], "the one still wanted, alone");
        assert_eq!(std::fs::read_dir(dir.path().join("outgoing")).unwrap().count(), 1);
        assert_eq!(ahead.take(&files[0], PhotoQuality::Sd, &out).await, Taken::Unknown);
    }

    /// A task ended without a word (its runtime went while the photo
    /// waited for its slot): the next plan makes it anew and says its
    /// size, and `take` of another such photo has nothing.
    #[test]
    fn a_photo_whose_task_ended_unsaid_is_planned_anew() {
        let dir = tempfile::tempdir().unwrap();
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let other = written(&dir, "b.jpg", &camera_jpeg(1600, 40, true));
        let gone = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let held_slots = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        gone.block_on(async {
            let _held = held_slots.clone().acquire_owned().await.unwrap();
            let _plans = plans_waiting(&ahead, &[photo.clone(), other.clone()], &out, &held_slots).await;
        });
        drop(gone);
        assert_eq!(ahead.kept(), 2, "left without a word");
        let live = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        live.block_on(async {
            assert_eq!(ahead.take(&other, PhotoQuality::Sd, &out).await, Taken::Unknown);
            let plan = ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await;
            let (jpeg, dim) = smaller_photo(&photo, PhotoQuality::Sd).unwrap();
            assert_eq!(plan, PhotoPlan { as_is: false, size: std::fs::metadata(&photo).unwrap().len(), expected: jpeg.len() as u64, dim: Some(dim) });
            assert!(matches!(ahead.take(&photo, PhotoQuality::Sd, &out).await, Taken::Made(_)));
        });
        assert_eq!(ahead.decoded(), 1);
        assert_eq!(ahead.kept(), 0);
    }

    /// SD and HD of one photo are kept side by side; taking one removes
    /// the other, and `forget` removes everything made of a photo.
    #[tokio::test(flavor = "multi_thread")]
    async fn levels_of_one_photo_live_together_until_one_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let photo = written(&dir, "a.jpg", &camera_jpeg(2700, 1800, true));
        let other = written(&dir, "b.jpg", &camera_jpeg(2700, 1800, true));
        let out = MadeIn::Folders(dir.path().join("outgoing"));
        let ahead = Ahead::default();
        let (sd, hd) = (ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await, ahead.plan(&photo, PhotoQuality::Hd, &out, &slots()).await);
        assert!(sd.expected < hd.expected);
        ahead.plan(&other, PhotoQuality::Sd, &out, &slots()).await;
        let count = || std::fs::read_dir(dir.path().join("outgoing")).unwrap().count();
        assert_eq!(count(), 3);
        let Taken::Made(made) = ahead.take(&photo, PhotoQuality::Hd, &out).await else { panic!("made") };
        assert_eq!(made.bytes, hd.expected);
        assert_eq!(count(), 2, "SD went, HD is the sending's");
        assert_eq!(ahead.take(&photo, PhotoQuality::Sd, &out).await, Taken::Unknown);
        ahead.forget(&other, &out).await;
        assert_eq!(count(), 1);
        assert!(made.file.is_file());
        assert_eq!(ahead.kept(), 0);
    }

    /// A channel's place: the file right in its folder as `<n>-<stem>.jpg`,
    /// a copy's time left out of the stem.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_channels_photo_is_a_file_of_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let copies = dir.path().join("outgoing");
        std::fs::create_dir_all(&copies).unwrap();
        let photo = copies.join("1734-IMG_7.png");
        std::fs::write(&photo, camera_jpeg(2700, 1800, true)).unwrap();
        let out = MadeIn::Files(copies.clone());
        let ahead = Ahead::default();
        assert!(!ahead.plan(&photo, PhotoQuality::Sd, &out, &slots()).await.as_is);
        let Taken::Made(made) = ahead.take(&photo, PhotoQuality::Sd, &out).await else { panic!("made") };
        assert_eq!(made.file.parent(), Some(copies.as_path()));
        let name = made.file.file_name().unwrap().to_string_lossy().into_owned();
        let (n, rest) = name.split_once('-').unwrap();
        assert!(n.bytes().all(|b| b.is_ascii_digit()) && rest == "IMG_7.jpg", "{name}");
    }

    /// The level is read from what the page sends and from the fields of
    /// a chat's placeholder, an older app's `original: true` as `full`.
    #[test]
    fn the_level_is_read_from_its_name_and_from_old_fields() {
        assert_eq!(PhotoQuality::of_name(None), PhotoQuality::Sd);
        assert_eq!(PhotoQuality::of_name(Some("nope")), PhotoQuality::Sd);
        for q in LEVELS {
            assert_eq!(PhotoQuality::of_name(Some(q.as_str())), q);
            assert_eq!(PhotoQuality::of_fields(&serde_json::json!({ "quality": q.as_str() })), q);
            assert_eq!(serde_json::to_value(q).unwrap(), serde_json::json!(q.as_str()));
        }
        assert_eq!(PhotoQuality::of_fields(&serde_json::json!({})), PhotoQuality::Sd);
        assert_eq!(PhotoQuality::of_fields(&serde_json::json!({ "original": true })), PhotoQuality::Full);
        assert_eq!(PhotoQuality::of_fields(&serde_json::json!({ "original": false })), PhotoQuality::Sd);
        assert_eq!(PhotoQuality::of_fields(&serde_json::json!({ "quality": "hd", "original": true })), PhotoQuality::Hd);
    }
}
