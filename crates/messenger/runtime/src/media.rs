// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Attachments: glue between the DM module (message rows), the media
//! module (blobs and transfers) and the outbox. Uploads and downloads run
//! in background tasks; progress reaches the host as `transfer.progress`
//! events.
//!
//! A photo is made smaller before its upload to the level the user chose
//! (`PhotoQuality`: SD by default, HD, or Full, the file as it is), and a
//! video is written anew to it where the platform gives its codecs
//! (`set_video_transcoder`): the transfer is in the preparing stage
//! meanwhile. Transfers the closing of the app interrupted
//! start again by themselves once a session runs, and a transfer waiting
//! for its next attempt makes it at once when the relays come back; one
//! whose attempts ran out while the connection was lost starts again then.

use crate::{MessengerRuntime, REGION_FALLBACK};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use messenger_core::traits::UiEvent;
use messenger_core::{MessengerError, Result, TextFormat};
use messenger_dm::{DmService, MessageView};
use messenger_ingress::Outbox;
pub use messenger_media::descriptor::MAX_SEND_BYTES;
use messenger_media::descriptor::valid_thumb;
use messenger_media::download::{copy_to_new, save_copy};
use messenger_media::service::{progress_of, short_reason, SMALL_BYTES};
use messenger_media::{
    Cancelled, MediaDescriptor, MediaKind, MediaServerInput, MediaServerView, MediaService, Paused, Progress, ProgressSink, Publishing,
    TransferStage, TransferView,
};
use messenger_store::media::{DIR_DOWN, DIR_UP, REASON_GONE, REASON_INTERRUPTED, ST_FAILED, ST_PAUSED, ST_QUEUED, ST_RUNNING, ST_WAITING_RETRY};
use crate::relays::ServersMode;
use nostr::key::Keys;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, Semaphore};

pub const UI_EVENT_TRANSFER: &str = "transfer.progress";
/// Received files up to this size are fetched without asking.
pub const AUTO_DOWNLOAD_BYTES: u64 = SMALL_BYTES;
/// Largest file handed to the UI inline (previews).
pub const MAX_INLINE_BYTES: u64 = 24 * 1024 * 1024;

/// Largest recording accepted from the UI in one call.
pub const MAX_RECORDING_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes a file pasted into a chat may have: it crosses the IPC
/// whole (as base64 on a phone). A larger file is attached by its path.
pub const MAX_PASTE_BYTES: u64 = 64 * 1024 * 1024;
/// The most pixels a picture of a computer's clipboard may have.
pub use messenger_avatar::MAX_CLIP_PIXELS;
/// How long a folder of `outgoing/` that nothing names is kept (`sweep_outgoing`).
const OUTGOING_KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 3600);
/// The largest picked picture the composer is handed whole, as a `data:`
/// url: a small one costs nothing to cross the bridge and to draw. A
/// larger one is drawn from its preview (`MessengerRuntime::photo_thumb`):
/// an album of camera photos handed over whole filled the page with
/// hundreds of megabytes of text and of decoded pixels, for tiles a
/// finger wide.
pub const PICKED_INLINE_BYTES: u64 = 256 * 1024;
/// The longer side of the copy a large picture is shown from in a
/// conversation (`MessengerRuntime::media_display`).
pub const DISPLAY_SIDE: u32 = 1280;
/// The JPEG quality of that copy.
const DISPLAY_QUALITY: u8 = 80;
/// A picture whose longer side is within this is shown from its own file:
/// every photo sent in SD is.
const DISPLAY_AS_IS_SIDE: u32 = 1600;
/// The longer side of the copy a picture is shown from in a tile of an
/// album, where it stands beside others: a row of two on a phone is 640
/// pixels of the screen a tile. A conversation of albums drawn from
/// copies of `DISPLAY_SIDE` decoded four times the pixels its tiles show.
pub const TILE_SIDE: u32 = 640;
/// A picture whose longer side is within this is shown in a tile from its
/// own file.
const TILE_AS_IS_SIDE: u32 = 800;
/// How long a copy made for showing is kept (`sweep_display`); it is made
/// again when its picture is next shown.
const DISPLAY_KEEP: std::time::Duration = std::time::Duration::from_secs(14 * 24 * 3600);

/// The copies made for showing (`MessengerRuntime::media_display`) in
/// `dir` that are older than `DISPLAY_KEEP` go; how many went. A folder
/// that is not there has nothing to sweep.
pub async fn sweep_display(dir: &Path, now: std::time::SystemTime) -> usize {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else { return 0 };
    let mut gone = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let old = match entry.metadata().await.ok().and_then(|m| m.modified().ok()) {
            Some(at) => now.duration_since(at).is_ok_and(|age| age > DISPLAY_KEEP),
            None => false,
        };
        if old && tokio::fs::remove_file(entry.path()).await.is_ok() {
            gone += 1;
        }
    }
    gone
}

/// The copy of the picture `bytes` for showing: a JPEG whose longer side
/// is at most `side`, from the pixels alone. `None` for what is
/// shown from its own file: a picture that moves, one seen through, one
/// that does not decode. It decodes: called off the runtime's threads.
fn display_jpeg(bytes: &[u8], side: u32) -> Option<Vec<u8>> {
    if !messenger_avatar::still_photo(bytes) {
        return None;
    }
    let img = messenger_avatar::decode_opaque(bytes).ok()??;
    Some(messenger_avatar::photo_jpeg(&img, side, DISPLAY_QUALITY))
}

/// A photo made smaller, its size, the preview the message carries, the
/// frame of a video: the same for chats, groups and channels.
pub use messenger_media::prepare::{PhotoPlan, PhotoQuality, Poster, PHOTO_HD_MAX_BYTES, PHOTO_HD_QUALITY, PHOTO_HD_SIDE, PHOTO_MAX_BYTES, PHOTO_QUALITY, PHOTO_SIDE};
use messenger_media::prepare::{of_poster, picture_size, Ahead, MadeIn, Taken};
use messenger_media::video::{self, TranscodeError, VideoInfo, VideoPlan};
/// The platform's codecs a host gives (`MessengerRuntime::set_video_transcoder`).
pub use messenger_media::video::VideoTranscoder;

/// What a transfer is in while it is not over.
const NOT_OVER: [&str; 5] = [ST_QUEUED, ST_RUNNING, ST_WAITING_RETRY, ST_PAUSED, ST_FAILED];
/// Failures that mean the connection was lost: such a transfer starts
/// again by itself when the network is back.
const LOST_CONNECTION: [&str; 2] = ["err.network", "err.timeout"];

pub use messenger_media::prepare::PHOTO_SLOTS;

/// A voice message or a video circle as the UI hands it over.
pub struct Recording {
    pub kind: MediaKind,
    /// As the recorder reported it; codec parameters are dropped.
    pub mime: String,
    pub duration_ms: Option<u64>,
    pub waveform: Option<Vec<u8>>,
    pub bytes: Vec<u8>,
}

pub(crate) struct AttachmentMeta {
    pub(crate) kind: MediaKind,
    pub(crate) mime: String,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) waveform: Option<Vec<u8>>,
    /// The preview and the size of a file sent already (a forward that
    /// goes up again): what a video had of its poster.
    pub(crate) thumb: Option<String>,
    pub(crate) dim: Option<(u32, u32)>,
}

/// A picked file waiting in the composer (`MessengerRuntime::picked`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct PickedView {
    /// Where it is on this device; what is sent.
    pub path: String,
    pub name: String,
    /// `image`, `video`, `audio` or `file`.
    pub kind: String,
    /// The type it is sent as, by its name.
    pub mime: String,
    pub size: u64,
    /// A picture as a `data:` url; `None` for anything else.
    pub preview: Option<String>,
}

/// `audio/webm;codecs=opus` → `audio/webm`.
fn base_mime(mime: &str) -> String {
    mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

struct UiSink(broadcast::Sender<UiEvent>);

impl ProgressSink for UiSink {
    fn progress(&self, p: Progress) {
        let _ = self.0.send(UiEvent {
            name: UI_EVENT_TRANSFER.into(),
            payload: serde_json::to_value(&p).unwrap_or(serde_json::Value::Null),
        });
    }
}

fn updated_event(chat_id: &str, message_id: &str) -> UiEvent {
    UiEvent {
        name: messenger_dm::UI_EVENT_DM_UPDATED.into(),
        payload: serde_json::json!({ "chat_id": chat_id, "message_id": message_id }),
    }
}

/// The name a pasted file is written under: a picture as `image.<what its
/// bytes are>` (or its own name with that extension), anything else by its
/// own name made safe, `file` when it has none.
fn pasted_name(name: Option<&str>, bytes: &[u8]) -> String {
    let safe = name.map(messenger_media::descriptor::safe_name).filter(|n| !n.is_empty() && n != "file");
    match messenger_avatar::picture_ext(bytes) {
        Some(ext) => {
            let stem = safe.as_deref().map(|n| n.rsplit_once('.').map_or(n, |(stem, _)| stem)).filter(|s| !s.is_empty());
            format!("{}.{ext}", stem.unwrap_or("image"))
        }
        None => safe.unwrap_or_else(|| "file".into()),
    }
}

/// Can the file be sent: a file, not empty, within `MAX_SEND_BYTES` (what
/// others send may be larger; see `messenger_media::descriptor`).
fn sendable(meta: &std::fs::Metadata) -> Result<()> {
    let refused = if !meta.is_file() {
        "err.not_a_file"
    } else if meta.len() == 0 {
        "err.file_empty"
    } else if meta.len() > MAX_SEND_BYTES {
        "err.file_too_large"
    } else {
        return Ok(());
    };
    Err(MessengerError::Invalid(refused.into()))
}

/// Folders of `outgoing/` that nothing names any more and that are older
/// than `OUTGOING_KEEP` at `now`: files picked or pasted into a chat and
/// never sent. What a message or a transfer names stays (a sent file is its
/// own copy, an upload may resume): the texts that name `outgoing` are read
/// once, not once a folder. Returns how many went.
pub async fn sweep_outgoing(store: &messenger_store::Store, outgoing: &Path, now: std::time::SystemTime) -> Result<usize> {
    let Ok(mut dirs) = tokio::fs::read_dir(outgoing).await else { return Ok(0) };
    let mut old = Vec::new();
    while let Some(entry) = dirs.next_entry().await? {
        let meta = entry.metadata().await?;
        let aged = meta.modified().ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age > OUTGOING_KEEP);
        let name = entry.file_name().to_string_lossy().into_owned();
        if meta.is_dir() && aged && !name.is_empty() {
            old.push((name, entry.path()));
        }
    }
    if old.is_empty() {
        return Ok(0);
    }
    let named = messenger_store::messages::paths_mentioning(store, "outgoing").await?;
    let mut gone = 0;
    for (name, path) in old {
        // A name that turns up by chance in other text only keeps a folder that could have gone.
        if named.iter().any(|t| t.contains(&name)) {
            continue;
        }
        if tokio::fs::remove_dir_all(&path).await.is_ok() {
            gone += 1;
        }
    }
    Ok(gone)
}

/// The folder of `path` when the app made it in `outgoing/` (one folder
/// for each file there): a copy of what was picked on Android, a
/// recording, a photo made smaller. `None` for a file the user picked
/// where it is, which is never removed.
fn own_copy(outgoing: &Path, path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?;
    (dir.parent()? == outgoing).then(|| dir.to_path_buf())
}

/// Remove the folder of `path` when the app made it (`own_copy`): nothing
/// refers to that file any more.
async fn drop_own_copy(outgoing: &Path, path: &Path) {
    if let Some(dir) = own_copy(outgoing, path) {
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
}

/// Whether `path` lies inside `dir`, with links and `..` resolved. `false`
/// when either cannot be resolved.
async fn inside(dir: &Path, path: &Path) -> bool {
    match (tokio::fs::canonicalize(dir).await, tokio::fs::canonicalize(path).await) {
        (Ok(dir), Ok(path)) => path.starts_with(dir),
        _ => false,
    }
}

/// What `MessengerRuntime::media_download_start` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadStart {
    /// The file is on this device: where.
    Here(PathBuf),
    /// The automatic path decided not to fetch it (see `media_download`).
    NotStarted,
    /// A transfer of it runs, or waits for its turn: its row tells the rest.
    Started,
}

/// What a download comes to before anything is asked of a server.
enum Decided {
    Here(PathBuf),
    NotStarted,
    /// Its chat and what to fetch.
    Fetch(String, Box<MediaDescriptor>),
}

/// The downloads `media_download_start` let go whose task has not ended,
/// by media folder and message: one more start of the same message
/// meanwhile is told it is started, and makes no second row (the row of
/// the first may not be there yet). A set of the process, not of a
/// runtime: two runtimes of one folder are one set.
static STARTING: std::sync::Mutex<std::collections::BTreeSet<(PathBuf, String)>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// One entry of `STARTING`, held by the task of its download: it goes when
/// the task ends, however it ends.
struct Starting((PathBuf, String));

impl Starting {
    /// `None` when a task of the message is in the set already. The entry
    /// is made only for the one that took the place, and after the set is
    /// let go: one made and dropped for a second start would take the set
    /// again while it is held (its `Drop`), and would take the first's
    /// place out of it.
    fn take(cache_dir: &Path, message_id: &str) -> Option<Starting> {
        let key = (cache_dir.to_path_buf(), message_id.to_string());
        let fresh = STARTING.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone());
        fresh.then(|| Starting(key))
    }

    #[cfg(test)]
    fn held(cache_dir: &Path, message_id: &str) -> bool {
        STARTING.lock().unwrap_or_else(|e| e.into_inner()).contains(&(cache_dir.to_path_buf(), message_id.to_string()))
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        STARTING.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// Everything a download task needs, detached from the runtime's lifetime.
#[derive(Clone)]
struct FetchJob {
    dm: DmService,
    media: MediaService,
    ui: broadcast::Sender<UiEvent>,
}

impl FetchJob {
    /// Fetch the attachment of a message; its row learns where the file is
    /// (and loses the mark of a file gone, `FIELD_GONE`). A file no server
    /// holds any more (`err.gone`) marks the row so: the bubble says it,
    /// and nothing fetches it by itself again.
    async fn run(self, message_id: String, chat_id: String, d: MediaDescriptor, manual: bool) -> Result<Option<PathBuf>> {
        let sink = UiSink(self.ui.clone());
        let path = match self.media.run_download(&message_id, &chat_id, &d, manual, &sink).await {
            Ok(path) => path,
            Err(e) => {
                if short_reason(&e) == REASON_GONE && self.dm.media_set_gone(&message_id, true).await.unwrap_or(false) {
                    let _ = self.ui.send(updated_event(&chat_id, &message_id));
                }
                return Err(e);
            }
        };
        if let Some(p) = &path {
            self.dm.media_set_local_path(&message_id, &p.to_string_lossy()).await?;
            let _ = self.ui.send(updated_event(&chat_id, &message_id));
            // The same file sent from here goes as these chunks within the
            // window of the shortest retention, counted from the message:
            // its chunks live by the retention of whoever put them up.
            if let Ok(Some(m)) = messenger_store::messages::get(self.dm.store(), &message_id).await {
                self.media.know_fetched(&d, m.created_at).await;
            }
        }
        Ok(path)
    }
}

/// Everything an upload task needs, detached from the runtime's lifetime.
#[derive(Clone)]
struct UploadJob {
    groups: messenger_groups::GroupService,
    dm: DmService,
    media: MediaService,
    outbox: Outbox,
    ui: broadcast::Sender<UiEvent>,
    keys: Keys,
    /// Where a photo made smaller is written (`outgoing/` of the data folder).
    outgoing: PathBuf,
    /// See `PHOTO_SLOTS`; shared by every upload of the runtime.
    photo_slots: Arc<Semaphore>,
    /// See `Preparing`; shared by every upload of the runtime.
    preparing: Preparing,
    /// The transcoder, its slots and the words to stop each transcode
    /// (`crate::video`); shared by every upload of the runtime.
    videos: crate::video::Videos,
}

/// The local mark of a video sent as it is though its level asked for it
/// to be written anew: the platform could not (`TranscodeError::Failed`).
/// Kept on the placeholder only, as the level is (messenger-dm
/// `LOCAL_FIELDS`): never on the message that goes.
pub const FIELD_UNCOMPRESSED: &str = "uncompressed";

/// How long a transcode the system interrupted (an iPhone whose app left
/// the screen) waits before it starts again from the beginning: a frozen
/// app does not run it, and it keeps a loop from spinning.
const INTERRUPTED_AGAIN: std::time::Duration = std::time::Duration::from_secs(2);
/// How often a transcode looks at its row, for a pause or a cancel from
/// another process (one of this runtime is heard at once, `Videos::stop`).
const ROW_LOOK: std::time::Duration = std::time::Duration::from_millis(500);

/// The uploads in the preparing stage now, by transfer. Only one job
/// prepares a transfer: a pause and a resume while it waits for its slot
/// leave it to the job that waits already.
pub(crate) type Preparing = Arc<tokio::sync::Mutex<HashSet<String>>>;

/// What preparing an upload left to do.
#[derive(Debug, PartialEq, Eq)]
enum Prepared {
    /// The upload goes on with the file its row names now.
    GoOn,
    /// Paused or cancelled meanwhile: whoever did it told the placeholder.
    /// Or another job prepares it, and goes on with it.
    Stopped,
}

impl UploadJob {
    fn updated(&self, chat_id: &str, message_id: &str) {
        let _ = self.ui.send(updated_event(chat_id, message_id));
    }

    /// Before its first run a photo is made smaller (`smaller_photo`), and
    /// a video picked is written anew when the platform can (`transcode`;
    /// never a recording), to the level its placeholder keeps
    /// (`PhotoQuality::of_fields`; an older app's `original: true` is
    /// `full`), unless that is Full: the transfer is in the
    /// preparing stage meanwhile, and the transfer and the placeholder
    /// follow the new file. One resumed before it ran goes back to the
    /// queue first, so that a pause or a cancel meanwhile is heard. Only
    /// one job prepares a transfer (`Preparing`): another one steps aside,
    /// and the one that prepares it goes on with it. One whose row names
    /// the file an earlier run prepared (`follow_the_row`) is not prepared
    /// again. Whatever fails, the file goes as it is.
    async fn prepare(&self, transfer_id: &str, placeholder: &str, chat_id: &str, sink: &UiSink) -> Prepared {
        let Ok(Some(t)) = self.media.transfer(transfer_id).await else { return Prepared::GoOn };
        let Ok(Some(ph)) = self.dm.message(placeholder).await else { return Prepared::GoOn };
        let forward = ph.fwd.is_some();
        let fields = ph.media.unwrap_or_else(|| serde_json::json!({}));
        let (fields, followed) = self.follow_the_row(&t, placeholder, chat_id, fields).await;
        let kind = fields.get("kind").and_then(|v| v.as_str());
        let photo = kind == Some(MediaKind::Image.as_str());
        // A video picked (never a circle, which is a recording) and a
        // platform that writes one anew.
        let transcoder = if kind == Some(MediaKind::Video.as_str()) { self.videos.transcoder() } else { None };
        let full = PhotoQuality::of_fields(&fields) == PhotoQuality::Full;
        // A photo made smaller as it was picked, taken by its sending already.
        let made = photo && t.local_path.as_deref().is_some_and(|p| Ahead::shared().made_here(Path::new(p)));
        // A video picked that goes as it is still says its picture and its
        // length, as the platform reads them, where the page gave none.
        if let (true, false, false, Some(tr)) = (full, followed, forward, &transcoder) {
            if t.attempts == 0 && t.done_bytes == 0 {
                self.read_as_is(&t, placeholder, chat_id, fields, tr.as_ref()).await;
            }
            return Prepared::GoOn;
        }
        // A photo is prepared at Full too: it goes without its metadata.
        if followed || made || !(photo || transcoder.is_some()) || (full && !photo) || t.attempts > 0 || t.done_bytes > 0 {
            return Prepared::GoOn;
        }
        {
            // Held while the row goes back to the queue: a job that stops
            // decides under it whether it prepares again.
            let mut preparing = self.preparing.lock().await;
            if t.status != ST_QUEUED && !self.media.queue_again(transfer_id).await.unwrap_or(false) {
                return Prepared::GoOn;
            }
            if !preparing.insert(transfer_id.to_string()) {
                // Another job prepares it: the bubble hears it is queued again.
                let _ = self.media.emit_stage(transfer_id, TransferStage::Preparing, sink).await;
                return Prepared::Stopped;
            }
        }
        let prepared = loop {
            let _ = self.media.emit_stage(transfer_id, TransferStage::Preparing, sink).await;
            let prepared = match &transcoder {
                Some(tr) => self.transcode(&t, placeholder, chat_id, fields.clone(), tr.clone(), sink).await,
                None => self.make_smaller(&t, placeholder, chat_id, fields.clone()).await,
            };
            let mut preparing = self.preparing.lock().await;
            // Paused and resumed meanwhile: the job of the resume stepped
            // aside for this one, which prepares it again. Not once the
            // runtime ends: the row stays queued for the next start.
            if prepared == Prepared::Stopped && !self.videos.ended() && self.queued(transfer_id).await {
                continue;
            }
            preparing.remove(transfer_id);
            break prepared;
        };
        self.media.stage_over(transfer_id, TransferStage::Preparing);
        prepared
    }

    /// A picture's placeholder gets the preview of the file that goes,
    /// unless it has one; the bubble is told. The one read as the photo
    /// was made ready is taken (`Ahead::thumb_for`); a file never read
    /// here is decoded in a photo slot, so an album is never decoded all
    /// at once.
    async fn add_thumb(&self, placeholder: &str, chat_id: &str, local_path: &str) {
        let Ok(Some(ph)) = self.dm.message(placeholder).await else { return };
        let Some(fields) = ph.media else { return };
        if fields.get("kind").and_then(|v| v.as_str()) != Some(MediaKind::Image.as_str()) || fields.get("thumb").is_some() {
            return;
        }
        let Some(thumb) = Ahead::shared().thumb_for(Path::new(local_path), &self.photo_slots).await else { return };
        // The placeholder as it is now: the upload may have told it more.
        let Ok(Some(ph)) = self.dm.message(placeholder).await else { return };
        let mut fields = ph.media.unwrap_or_else(|| serde_json::json!({}));
        fields["thumb"] = thumb.into();
        if messenger_store::messages::set_media_json(self.dm.store(), placeholder, &fields.to_string()).await.is_ok() {
            self.updated(chat_id, placeholder);
        }
    }

    async fn queued(&self, transfer_id: &str) -> bool {
        matches!(self.media.transfer(transfer_id).await, Ok(Some(t)) if t.status == ST_QUEUED)
    }

    /// The row of the upload names another file than its placeholder: a
    /// photo was made smaller, or a video written anew, and the app ended
    /// before the placeholder was told. The placeholder follows the row, so
    /// the message says what is sent: a video's picture and length as the
    /// platform reads the new file (over the source's), a picture's size as
    /// its file says. A copy the app made of the first file goes. Its
    /// fields as they are then, and whether it followed: the file of the
    /// row is prepared already.
    async fn follow_the_row(
        &self,
        t: &TransferView,
        placeholder: &str,
        chat_id: &str,
        mut fields: serde_json::Value,
    ) -> (serde_json::Value, bool) {
        let Some(sent) = t.local_path.as_deref() else { return (fields, false) };
        let Some(named) = fields.get("local_path").and_then(|v| v.as_str()).map(String::from) else { return (fields, false) };
        if named == sent {
            return (fields, false);
        }
        let video = fields.get("kind").and_then(|v| v.as_str()) == Some(MediaKind::Video.as_str());
        let probed = match self.videos.transcoder() {
            Some(transcoder) if video => transcoder.probe(Path::new(sent)).await.ok(),
            _ => None,
        };
        let dim = match &probed {
            Some(info) => Some(info.upright()).filter(|(w, h)| *w > 0 && *h > 0),
            None => picture_size(Path::new(sent)).await,
        };
        if let Some(info) = probed.filter(|i| i.duration_ms > 0) {
            fields["duration_ms"] = info.duration_ms.into();
        }
        let fields = self.point_at(placeholder, chat_id, fields, t, dim).await;
        drop_own_copy(&self.outgoing, Path::new(&named)).await;
        (fields, true)
    }

    /// The placeholder names the file `t` sends now: its name, type, size,
    /// place and, for a picture, how large it is shown.
    async fn point_at(
        &self,
        placeholder: &str,
        chat_id: &str,
        mut fields: serde_json::Value,
        t: &TransferView,
        dim: Option<(u32, u32)>,
    ) -> serde_json::Value {
        fields["name"] = t.file_name.clone().into();
        fields["mime"] = t.mime.clone().into();
        fields["size"] = t.size.into();
        fields["local_path"] = t.local_path.clone().unwrap_or_default().into();
        if let Some((w, h)) = dim {
            fields["dim"] = serde_json::json!([w, h]);
        }
        let _ = messenger_store::messages::set_media_json(self.dm.store(), placeholder, &fields.to_string()).await;
        self.updated(chat_id, placeholder);
        fields
    }

    /// See `prepare`: the photo of `t` made smaller, when that is worth it,
    /// or written without its metadata when it goes as it is (`for_sending`).
    /// The one made as it was picked (`Ahead`) is taken, waited for while
    /// it is being made: never made twice. Otherwise only `PHOTO_SLOTS`
    /// photos at once: the others stay in the preparing stage meanwhile. A
    /// copy the app made of the photo goes once the new file takes its
    /// place.
    async fn make_smaller(&self, t: &TransferView, placeholder: &str, chat_id: &str, fields: serde_json::Value) -> Prepared {
        let transfer_id = t.id.as_str();
        let source = PathBuf::from(t.local_path.clone().unwrap_or_default());
        let quality = PhotoQuality::of_fields(&fields);
        let made_in = MadeIn::Folders(self.outgoing.clone());
        // Before a slot is taken: the photo being made ahead waits for one.
        let (path, dim, slot) = match Ahead::shared().take(&source, quality, &made_in).await {
            Taken::AsIs => return Prepared::GoOn,
            Taken::Made(made) => {
                // A pause or a cancel came while it waited; or the row names
                // another file already, and that one goes.
                match self.media.transfer(transfer_id).await {
                    Ok(Some(now)) if now.status == ST_QUEUED && now.local_path == t.local_path => {}
                    Ok(Some(now)) if now.status == ST_QUEUED || now.status == ST_PAUSED => {
                        let queued = now.status == ST_QUEUED;
                        // Kept for its next run, should it be resumed.
                        Ahead::shared().put_back(&source, quality, &made_in, made).await;
                        return if queued { Prepared::GoOn } else { Prepared::Stopped };
                    }
                    // Cancelled meanwhile: nothing will send it.
                    _ => {
                        drop_own_copy(&self.outgoing, &made.file).await;
                        return Prepared::Stopped;
                    }
                }
                (made.file, made.dim, None)
            }
            Taken::Unknown => {
                // Held until the new file is written.
                let Ok(slot) = self.photo_slots.clone().acquire_owned().await else { return Prepared::GoOn };
                // A pause or a cancel came while it waited; or the row names
                // another file already, and that one goes.
                match self.media.transfer(transfer_id).await {
                    Ok(Some(now)) if now.status == ST_QUEUED && now.local_path == t.local_path => {}
                    Ok(Some(now)) if now.status == ST_QUEUED => return Prepared::GoOn,
                    _ => return Prepared::Stopped,
                }
                let made = Ahead::shared().make_now(&source, quality, &made_in).await;
                // A pause or a cancel came meanwhile.
                match self.media.transfer(transfer_id).await {
                    Ok(Some(now)) if now.status == ST_QUEUED => {}
                    _ => {
                        if let Some(made) = made {
                            drop_own_copy(&self.outgoing, &made.file).await;
                        }
                        return Prepared::Stopped;
                    }
                }
                let Some(made) = made else { return Prepared::GoOn };
                (made.file, made.dim, Some(slot))
            }
        };
        drop(slot);
        // The row first: should the app end before the placeholder is
        // told, the next run tells it (`follow_the_row`).
        let view = match self.media.replace_file(transfer_id, &path).await {
            Ok(Some(v)) => v,
            other => {
                drop_own_copy(&self.outgoing, &path).await;
                // Not queued any more: paused or cancelled meanwhile.
                return if matches!(other, Ok(None)) { Prepared::Stopped } else { Prepared::GoOn };
            }
        };
        self.point_at(placeholder, chat_id, fields, &view, dim).await;
        // Nothing refers to the full-size copy any more.
        drop_own_copy(&self.outgoing, &source).await;
        Prepared::GoOn
    }

    /// See `prepare`: a video that goes as it is (Full) read by the
    /// platform's `transcoder` (its probe only: never written anew, no
    /// preparing stage, no slot of the transcodes), once while the file
    /// stays as it is (`ProbeCache`), when its placeholder lacks its
    /// picture or its length: `fill_from_probe`. A probe that fails
    /// changes nothing, and the file goes.
    async fn read_as_is(&self, t: &TransferView, placeholder: &str, chat_id: &str, fields: serde_json::Value, transcoder: &dyn VideoTranscoder) {
        let lacks = |name: &str| fields.get(name).is_none_or(|v| v.is_null());
        if !lacks("dim") && !lacks("duration_ms") {
            return;
        }
        let Some(source) = t.local_path.as_deref() else { return };
        if let Ok(info) = video::ProbeCache::shared().read(transcoder, Path::new(source)).await {
            self.fill_from_probe(placeholder, chat_id, fields, &info).await;
        }
    }

    /// The placeholder's fields with the length of a video the platform
    /// read (over the one the page knew) and its size where they say none
    /// yet; told when they changed.
    async fn fill_from_probe(&self, placeholder: &str, chat_id: &str, mut fields: serde_json::Value, info: &VideoInfo) -> serde_json::Value {
        let mut changed = false;
        if info.duration_ms > 0 && fields.get("duration_ms").and_then(|v| v.as_u64()) != Some(info.duration_ms) {
            fields["duration_ms"] = info.duration_ms.into();
            changed = true;
        }
        let (w, h) = info.upright();
        if fields.get("dim").is_none_or(|d| d.is_null()) && w > 0 && h > 0 {
            fields["dim"] = serde_json::json!([w, h]);
            changed = true;
        }
        if changed && messenger_store::messages::set_media_json(self.dm.store(), placeholder, &fields.to_string()).await.is_ok() {
            self.updated(chat_id, placeholder);
        }
        fields
    }

    /// See `prepare`: the video of `t` written anew at its level
    /// (messenger-media `video::plan`) by the platform's `transcoder`, when
    /// that is worth it. One at a time (`VIDEO_SLOTS`, with the channels):
    /// the others stay in the preparing stage meanwhile, and the page hears
    /// how far it is (`Progress::prepared`). The new file is written as
    /// `<name>.mp4.part` in a folder of `outgoing/` and named `<name>.mp4`
    /// once whole; it takes the place of the source only when it is
    /// smaller, the row first, then the placeholder (its size, length and
    /// type), and a copy the app made of the source goes. A pause or a
    /// cancel stops it at once (`Videos::stop`; one from another process
    /// within `ROW_LOOK`), and nothing of it is left: a resume writes it
    /// from the start. One the system interrupted starts again by itself
    /// while the row is queued. One the platform could not write goes as
    /// it is, marked `FIELD_UNCOMPRESSED` on the placeholder.
    async fn transcode(
        &self,
        t: &TransferView,
        placeholder: &str,
        chat_id: &str,
        fields: serde_json::Value,
        transcoder: Arc<dyn VideoTranscoder>,
        sink: &UiSink,
    ) -> Prepared {
        let transfer_id = t.id.as_str();
        let source = PathBuf::from(t.local_path.clone().unwrap_or_default());
        let quality = PhotoQuality::of_fields(&fields);
        let mut fields = fields;
        loop {
            let Ok(info) = transcoder.probe(&source).await else { return Prepared::GoOn };
            let target = match video::plan(&info, quality) {
                VideoPlan::AsIs => {
                    self.fill_from_probe(placeholder, chat_id, fields, &info).await;
                    return Prepared::GoOn;
                }
                VideoPlan::Transcode(target) => target,
            };
            // It will be written anew: the page says so while it waits its turn.
            self.media.tell_prepared(transfer_id, 0, sink);
            // Held until the new file is written, or not.
            let Ok(slot) = self.videos.slots.clone().acquire_owned().await else { return Prepared::GoOn };
            // Known before the row is read: a pause after the read stops it.
            let running = self.videos.start(transfer_id);
            // A pause or a cancel came while it waited; or the row names
            // another file already, and that one goes.
            match self.media.transfer(transfer_id).await {
                Ok(Some(now)) if now.status == ST_QUEUED && now.local_path == t.local_path => {}
                Ok(Some(now)) if now.status == ST_QUEUED => return Prepared::GoOn,
                _ => return Prepared::Stopped,
            }
            if running.cancel.is_cancelled() {
                return Prepared::Stopped;
            }
            // How far it is starts again from nothing: told so, and the
            // page says it is a video being written anew.
            let _ = self.media.emit_stage(transfer_id, TransferStage::Preparing, sink).await;
            self.media.tell_prepared(transfer_id, 0, sink);
            let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.trim().is_empty());
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let dir = self.outgoing.join(format!("{stamp:x}"));
            let part = dir.join(format!("{}.mp4.part", stem.as_deref().unwrap_or("video")));
            if tokio::fs::create_dir_all(&dir).await.is_err() {
                return Prepared::GoOn;
            }
            let media = self.media.clone();
            let tell = |v: u16| media.tell_prepared(transfer_id, v, sink);
            // A pause or a cancel from another process changes the row alone.
            let row_stops = async {
                loop {
                    tokio::time::sleep(ROW_LOOK).await;
                    if !self.queued(transfer_id).await {
                        return;
                    }
                }
            };
            let done = video::transcode_told(transcoder.as_ref(), &source, &part, target, &running.cancel, tell, row_stops).await;
            drop(running);
            drop(slot);
            let done = match done {
                Ok(done) => done,
                Err(TranscodeError::Cancelled) => {
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    return Prepared::Stopped;
                }
                Err(TranscodeError::Interrupted) => {
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    if self.videos.ended() {
                        return Prepared::Stopped;
                    }
                    tokio::time::sleep(INTERRUPTED_AGAIN).await;
                    if self.videos.ended() || !self.queued(transfer_id).await {
                        return Prepared::Stopped;
                    }
                    continue;
                }
                Err(TranscodeError::Failed(why)) => {
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    eprintln!("messenger media: the video of {transfer_id} goes as it is: {why}");
                    fields[FIELD_UNCOMPRESSED] = true.into();
                    if messenger_store::messages::set_media_json(self.dm.store(), placeholder, &fields.to_string()).await.is_ok() {
                        self.updated(chat_id, placeholder);
                    }
                    // What the platform read of it stays true: its size and its length.
                    self.fill_from_probe(placeholder, chat_id, fields, &info).await;
                    return Prepared::GoOn;
                }
            };
            // Not smaller than the source: the source goes.
            let Some((path, _)) = video::keep_if_smaller(&part, t.size).await else {
                let _ = tokio::fs::remove_dir_all(&dir).await;
                self.fill_from_probe(placeholder, chat_id, fields, &info).await;
                return Prepared::GoOn;
            };
            // The row first: should the app end before the placeholder is
            // told, the next run tells it (`follow_the_row`).
            let view = match self.media.replace_file(transfer_id, &path).await {
                Ok(Some(v)) => v,
                other => {
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    // Not queued any more: paused or cancelled meanwhile.
                    return if matches!(other, Ok(None)) { Prepared::Stopped } else { Prepared::GoOn };
                }
            };
            let duration = Some(done.duration_ms).filter(|d| *d > 0).or(Some(info.duration_ms).filter(|d| *d > 0));
            if let Some(d) = duration {
                fields["duration_ms"] = d.into();
            }
            let dim = Some((done.width, done.height)).filter(|(w, h)| *w > 0 && *h > 0).or(Some(video::output_dim(&info, target)).filter(|(w, _)| *w > 0));
            self.point_at(placeholder, chat_id, fields, &view, dim).await;
            // Nothing refers to the copy of the source any more.
            drop_own_copy(&self.outgoing, &source).await;
            return Prepared::GoOn;
        }
    }

    /// The message could not go out: the transfer has failed (a retry
    /// finds the chunks stored and tries again), and the placeholder says
    /// so.
    async fn not_published(&self, publishing: Publishing<'_>, placeholder: &str, chat_id: &str, e: MessengerError) {
        let _ = publishing.failed(&e).await;
        let _ = self.dm.media_set_status(placeholder, "failed", Some(&short_reason(&e))).await;
        let _ = self.ui.send(UiEvent {
            name: "error".into(),
            payload: serde_json::json!({ "family": "media", "error": e.to_string() }),
        });
        self.updated(chat_id, placeholder);
    }

    /// The message took the place of the placeholder: the transfer is
    /// done, and the message may go out. Not when a cancel took the
    /// transfer meanwhile (its chunks are being removed): then the message
    /// goes, as the placeholder would have. A row that could not be told
    /// is told at the next cancel or resume (`settle_sent`).
    async fn may_go_out(&self, publishing: Publishing<'_>, message_id: &str) -> bool {
        match publishing.published(Some(message_id)).await {
            Ok(true) => true,
            Ok(false) => {
                let _ = self.dm.delete_local(message_id).await;
                false
            }
            Err(e) => {
                eprintln!("messenger media: the upload of {message_id} was not marked done: {e}");
                true
            }
        }
    }

    /// What `GroupsDriver::renew_stale_key` does, with what the job has:
    /// the new key goes out first, the group view learns of it.
    async fn renew_stale_key(&self, group_id: &str) -> Result<()> {
        let outcome = self.groups.renew_stale_key(&self.keys, group_id).await?;
        let publish = !outcome.publish.is_empty();
        for out in outcome.publish {
            self.outbox.enqueue(out).await?;
        }
        if publish {
            self.outbox.kick();
        }
        for ev in outcome.events {
            let _ = self.ui.send(ev);
        }
        Ok(())
    }

    /// The blob is stored and the chat is a group: the message goes out
    /// under the group key.
    async fn finish_in_group(
        &self,
        publishing: Publishing<'_>,
        placeholder: &str,
        chat_id: &str,
        envelope: messenger_core::Envelope,
        local: serde_json::Value,
    ) {
        let group_id = chat_id.trim_start_matches("group:").to_string();
        let lock = self.groups.lock_of(&group_id).await;
        let finished = {
            let _guard = lock.lock().await;
            // A key someone who left still knows is replaced first when I
            // manage the group; otherwise the message is refused below.
            if let Err(e) = self.renew_stale_key(&group_id).await {
                eprintln!("messenger media: the key of the group {group_id} was not renewed: {e}");
            }
            self.groups.media_finish(&self.keys, placeholder, envelope, local).await
        };
        match finished {
            Ok((message, out)) => {
                if self.may_go_out(publishing, &message.id).await {
                    if let Ok(local_id) = self.outbox.enqueue_message(out).await {
                        let _ = self.dm.attach_outbox(&message.id, &local_id).await;
                    }
                    self.outbox.kick();
                }
                self.updated(chat_id, &message.id);
            }
            Err(e) => self.not_published(publishing, placeholder, chat_id, e).await,
        }
    }

    async fn run(self, transfer_id: String, placeholder: String, chat_id: String) {
        let sink = UiSink(self.ui.clone());
        if self.prepare(&transfer_id, &placeholder, &chat_id, &sink).await == Prepared::Stopped {
            return;
        }
        // The file that goes: a photo made smaller is another one.
        let local_path = match self.media.transfer(&transfer_id).await {
            Ok(Some(t)) => t.local_path.unwrap_or_default(),
            _ => String::new(),
        };
        // A picture's preview is made while the file goes up.
        let thumb = tokio::spawn({
            let job = self.clone();
            let (placeholder, chat_id, local_path) = (placeholder.clone(), chat_id.clone(), local_path.clone());
            async move { job.add_thumb(&placeholder, &chat_id, &local_path).await }
        });
        // The transfer ends once the message is out (the publishing stage).
        let outcome = self.media.upload_to_publish(&transfer_id, &self.keys, None, &sink).await;
        let _ = thumb.await;
        match outcome {
            Ok(Some(publishing)) => {
                let mut descriptor = publishing.descriptor().clone();
                // The caption lives on the placeholder row, and how it is written.
                let row = self.dm.message(&placeholder).await.ok().flatten();
                let caption_format = TextFormat::from_name(row.as_ref().and_then(|m| m.fmt.as_deref()));
                // A forward that had to go up again says whom it is of.
                let fwd = row.as_ref().and_then(|m| m.fwd.clone());
                descriptor.caption = row.and_then(|m| m.text);
                let caption_format = if descriptor.caption.is_some() { caption_format } else { TextFormat::Plain };
                // What the app knew before the upload (a recording's kind,
                // length and outline) is on the placeholder too.
                if let Some(ph) = self.dm.message(&placeholder).await.ok().flatten().and_then(|m| m.media) {
                    if let Some(k) = ph.get("kind").and_then(|v| v.as_str()).and_then(MediaKind::parse) {
                        descriptor.kind = k;
                    }
                    if let Some(m) = ph.get("mime").and_then(|v| v.as_str()) {
                        descriptor.mime = m.to_string();
                    }
                    descriptor.duration_ms = ph.get("duration_ms").and_then(|v| v.as_u64());
                    descriptor.batch = ph.get("batch").and_then(|v| v.as_str()).map(String::from);
                    descriptor.pos = ph.get("pos").and_then(|v| v.as_u64()).and_then(|p| u32::try_from(p).ok());
                    descriptor.dim = ph.get("dim").and_then(|v| serde_json::from_value::<(u32, u32)>(v.clone()).ok());
                    descriptor.thumb = ph.get("thumb").and_then(|v| v.as_str()).filter(|t| valid_thumb(t)).map(String::from);
                    descriptor.waveform = ph
                        .get("waveform")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(|x| x.as_u64()).map(|x| x.min(255) as u8).collect());
                }
                let envelope = descriptor.to_envelope().with_format(caption_format).with_fwd(fwd.as_ref());
                let mut local = serde_json::to_value(&descriptor).unwrap_or_else(|_| serde_json::json!({}));
                local["local_path"] = serde_json::Value::String(local_path);
                local["transfer_id"] = serde_json::Value::String(transfer_id.clone());
                if chat_id.starts_with("group:") {
                    self.finish_in_group(publishing, &placeholder, &chat_id, envelope, local).await;
                    return;
                }
                match self.dm.media_finish(&self.keys, &placeholder, envelope, local).await {
                    Ok(p) => {
                        let message_id = p.message.id.clone();
                        if self.may_go_out(publishing, &message_id).await {
                            if let Ok(local_id) = self.outbox.enqueue_message(p.to_peer).await {
                                let _ = self.dm.attach_outbox(&p.tracking_id, &local_id).await;
                            }
                            if let Some(own) = p.to_self {
                                if let Ok(own_id) = self.outbox.enqueue_message(own).await {
                                    let _ = self.dm.attach_outbox_self(&p.tracking_id, &own_id).await;
                                }
                            }
                            self.outbox.kick();
                            if let Ok(events) = self.dm.sync_statuses().await {
                                for ev in events {
                                    let _ = self.ui.send(ev);
                                }
                            }
                        }
                        self.updated(&chat_id, &message_id);
                    }
                    Err(e) => self.not_published(publishing, &placeholder, &chat_id, e).await,
                }
            }
            Ok(None) => {
                // Paused or cancelled; the transfer row says which.
                let cancelled = matches!(
                    self.media.transfer(&transfer_id).await,
                    Ok(Some(t)) if t.status == "cancelled"
                );
                if cancelled {
                    let _ = self.dm.media_discard(&placeholder).await;
                    drop_own_copy(&self.outgoing, Path::new(&local_path)).await;
                } else {
                    let _ = self.dm.media_set_status(&placeholder, "paused", None).await;
                }
                self.updated(&chat_id, &placeholder);
            }
            // Another run of it is under way: the placeholder is that one's.
            Err(e) if short_reason(&e) == "err.transfer_in_progress" => {}
            Err(e) => {
                let reason = self
                    .media
                    .transfer(&transfer_id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|t| t.failure_reason)
                    .unwrap_or_else(|| short_reason(&e));
                let _ = self.dm.media_set_status(&placeholder, "failed", Some(&reason)).await;
                self.updated(&chat_id, &placeholder);
            }
        }
    }
}

/// The descriptor of the attachment of a message.
fn descriptor_in(m: &MessageView) -> Result<MediaDescriptor> {
    let fields = m.media.as_ref().ok_or_else(|| MessengerError::Invalid("the message has no attachment".into()))?;
    MediaDescriptor::from_fields(fields)
}

impl MessengerRuntime {
    pub fn media(&self) -> &MediaService {
        &self.media
    }

    /// Media servers of the manifest in use for the current region, when the
    /// Veydan servers are chosen; none otherwise. Credentials are never in a
    /// manifest; the user adds them. A server an earlier manifest brought and
    /// this one no longer lists is removed; the user's own servers stay.
    pub(crate) async fn seed_media_servers(&self) -> Result<()> {
        let veydan = self.relays.servers_mode().await? == Some(ServersMode::Veydan);
        let (manifest, _) = self.relays.current_manifest().await?;
        let region = self.relays.region().await.unwrap_or_else(|_| REGION_FALLBACK.into());
        let listed = if veydan { manifest.media_for_region(&region) } else { Vec::new() };
        let before = self.media.servers().await?;
        for old in &before {
            if old.source == "manifest" && !listed.iter().any(|m| m.id == old.id) {
                self.media.remove_server(&old.id).await?;
            }
        }
        for (i, m) in listed.into_iter().enumerate() {
            self.media
                .put_server(MediaServerInput {
                    id: Some(m.id.clone()),
                    kind: m.kind.clone(),
                    url: m.url.clone(),
                    bucket: m.bucket.clone(),
                    region: m.s3_region.clone(),
                    access_key: None,
                    secret_key: None,
                    priority: Some(10 + i as i64),
                    source: Some("manifest".into()),
                })
                .await?;
        }
        // The keeper of my avatar looks again when the servers changed.
        if self.media.servers().await? != before {
            self.avatars.kick();
        }
        Ok(())
    }

    pub async fn media_servers(&self) -> Result<Vec<MediaServerView>> {
        self.media.servers().await
    }

    /// The keeper of my avatar looks again after each change of the servers.
    pub async fn media_server_put(&self, input: MediaServerInput) -> Result<MediaServerView> {
        let view = self.media.put_server(input).await?;
        self.avatars.kick();
        Ok(view)
    }

    pub async fn media_server_remove(&self, id: &str) -> Result<()> {
        self.media.remove_server(id).await?;
        self.avatars.kick();
        Ok(())
    }

    pub async fn media_server_set_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        self.media.set_server_enabled(id, enabled).await?;
        self.avatars.kick();
        Ok(())
    }

    /// Verify credentials, create the bucket if needed, write and read a
    /// probe blob.
    pub async fn media_server_check(&self, id: &str) -> Result<()> {
        let keys = self.session_keys().await?;
        self.media.check_server(id, &keys).await
    }

    fn upload_job(&self, keys: Keys) -> UploadJob {
        UploadJob {
            groups: self.group_driver.groups.clone(),
            dm: self.dm.clone(),
            media: self.media.clone(),
            outbox: self.outbox.clone(),
            ui: self.ui.clone(),
            keys,
            outgoing: self.outgoing(),
            photo_slots: self.photo_slots.clone(),
            preparing: self.preparing.clone(),
            videos: self.videos.clone(),
        }
    }

    /// The platform's codecs, which write a video anew at the level it is
    /// sent at (messenger-media `video`), as the host gives them; `None`
    /// takes them away. Heard by every upload that prepares from now on,
    /// those taken up after a restart too. Without them every video goes
    /// as it is.
    pub fn set_video_transcoder(&self, transcoder: Option<Arc<dyn VideoTranscoder>>) {
        self.videos.set(transcoder);
    }

    /// Where the app keeps the files it sends from: copies of what was
    /// picked on Android, recordings, photos made smaller.
    fn outgoing(&self) -> PathBuf {
        self.config.data_dir().join("outgoing")
    }

    fn fetch_job(&self) -> FetchJob {
        FetchJob { dm: self.dm.clone(), media: self.media.clone(), ui: self.ui.clone() }
    }

    /// Attach a file to the chat with `to` (a person, or `group:<id>`).
    /// Returns the placeholder message at once; the upload continues in
    /// the background. A photo is made smaller first to `quality`
    /// (`PhotoQuality`; Full: as it is).
    pub async fn dm_send_file(
        &self,
        to: &str,
        path: &Path,
        caption: Option<&str>,
        batch: Option<&str>,
        quality: PhotoQuality,
    ) -> Result<MessageView> {
        self.dm_send_file_with(to, path, caption, TextFormat::Plain, batch.map(|b| (b, None)), quality, None).await
    }

    /// `dm_send_file` with a frame the UI took from a video (`Poster`):
    /// written anew as the preview the other side sees before it fetches
    /// the file. A frame that cannot be read is left out. `batch` carries
    /// the place of the file among those picked with it (`pos`).
    #[allow(clippy::too_many_arguments)]
    pub async fn dm_send_file_with(
        &self,
        to: &str,
        path: &Path,
        caption: Option<&str>,
        caption_format: TextFormat,
        batch: Option<(&str, Option<u32>)>,
        quality: PhotoQuality,
        poster: Option<Poster>,
    ) -> Result<MessageView> {
        if batch.is_some_and(|(b, _)| !messenger_media::descriptor::valid_batch(b)) {
            return Err(MessengerError::Invalid("err.bad_batch".into()));
        }
        self.send_attachment(to, path, caption, caption_format, None, batch, quality, poster, None).await
    }

    /// What a picked photo becomes at `quality` (messenger-media
    /// `PhotoPlan`): made smaller now into `outgoing/`, as its upload would
    /// make it (one at a time with the uploads, `PHOTO_SLOTS`), so the page
    /// says the exact size that goes, and the sending takes that file
    /// (`start_attachment`). Asked again, and asked while it is being made,
    /// it is the same file. Never fails: what cannot be read goes as it is.
    /// The caller checks the user picked `path`.
    pub async fn photo_plan(&self, path: &Path, quality: PhotoQuality) -> PhotoPlan {
        Ahead::shared().plan(path, quality, &MadeIn::Folders(self.outgoing()), &self.photo_slots).await
    }

    /// Everything `photo_plan` made, or is making, of `path` goes, at every
    /// level, its files too: the user no longer wants that photo (a tile
    /// removed from the tray, the tray emptied unsent, a photo replaced by
    /// its edit). One waiting for its turn is never made, so it holds no
    /// slot of a photo being sent. A sending of `path` in its preparing
    /// stage then makes the photo itself. The caller checks the user
    /// picked `path`.
    pub async fn photo_forget(&self, path: &Path) {
        Ahead::shared().forget(path, &MadeIn::Folders(self.outgoing())).await;
    }

    /// The preview of a picked photo for its tile in the composer, a small
    /// JPEG as a `data:` url: read as the photo is made ready at `quality`
    /// (`photo_plan`: once, in its turn, never a second decoding), and the
    /// very preview its message will carry. `None` for what does not
    /// decode. The caller checks the user picked `path`.
    pub async fn photo_thumb(&self, path: &Path, quality: PhotoQuality) -> Option<String> {
        let thumb = Ahead::shared().thumb(path, quality, &MadeIn::Folders(self.outgoing()), &self.photo_slots).await?;
        Some(format!("data:image/jpeg;base64,{thumb}"))
    }

    /// Bytes the user pasted into a chat (a file the webview handed over,
    /// a screenshot) written to `outgoing/` as a file the composer picks:
    /// the host lets a file there through as picked. A picture is named by
    /// what its bytes are, whatever name came with it (the app tells a
    /// type by the name); anything else keeps its name, made safe.
    pub async fn import_pasted(&self, name: Option<&str>, bytes: &[u8]) -> Result<PathBuf> {
        if bytes.is_empty() {
            return Err(MessengerError::Invalid("err.file_empty".into()));
        }
        if bytes.len() as u64 > MAX_PASTE_BYTES {
            return Err(MessengerError::Invalid("err.file_too_large".into()));
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = self.outgoing().join(format!("{stamp:x}"));
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(pasted_name(name, bytes));
        if let Err(e) = tokio::fs::write(&path, bytes).await {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return Err(e.into());
        }
        Ok(path)
    }

    /// `sweep_outgoing` of this runtime's folder and store.
    pub async fn sweep_outgoing(&self, now: std::time::SystemTime) -> Result<usize> {
        sweep_outgoing(&self.store, &self.outgoing(), now).await
    }

    /// The picture of a computer's clipboard (rows of RGBA pixels) as a
    /// PNG in `outgoing/`, like `import_pasted`.
    pub async fn import_clipboard_picture(&self, width: u32, height: u32, rgba: Vec<u8>) -> Result<PathBuf> {
        let png = tokio::task::spawn_blocking(move || messenger_avatar::png_of_rgba(width, height, &rgba))
            .await
            .map_err(|e| MessengerError::Io(e.to_string()))?
            .map_err(|e| MessengerError::Invalid(if e == messenger_avatar::AvatarError::TooLarge { "err.file_too_large" } else { "err.file_empty" }.into()))?;
        self.import_pasted(None, &png).await
    }

    /// Send something recorded in the app (voice message, video circle).
    /// The bytes are written to the messenger folder and sent from there.
    pub async fn dm_send_recording(&self, to: &str, mut rec: Recording, caption: Option<&str>) -> Result<MessageView> {
        if rec.bytes.is_empty() {
            return Err(MessengerError::Invalid("the recording is empty".into()));
        }
        if rec.bytes.len() as u64 > MAX_RECORDING_BYTES {
            return Err(MessengerError::Invalid("err.file_too_large".into()));
        }
        if !matches!(rec.kind, MediaKind::Voice | MediaKind::Circle) {
            return Err(MessengerError::Invalid("a recording is a voice message or a circle".into()));
        }
        let mime = base_mime(&rec.mime);
        let ok = match rec.kind {
            MediaKind::Voice => matches!(mime.as_str(), "audio/webm" | "audio/ogg" | "audio/mp4"),
            _ => matches!(mime.as_str(), "video/webm" | "video/mp4"),
        };
        if !ok {
            return Err(MessengerError::Invalid(format!("unsupported recording type {mime}")));
        }
        // Linux plays a circle of Android so too (messenger-media `webm`).
        if mime == "video/webm" {
            messenger_media::webm::clear_alpha_mode(&mut rec.bytes);
        }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let ext = match mime.as_str() {
            "audio/webm" => "weba",
            "audio/ogg" => "ogg",
            "audio/mp4" => "m4a",
            "video/mp4" => "mp4",
            _ => "webm",
        };
        let dir = self.config.data_dir().join("outgoing").join(format!("{stamp:x}"));
        tokio::fs::create_dir_all(&dir).await?;
        let path = dir.join(format!("{}.{ext}", rec.kind.as_str()));
        tokio::fs::write(&path, &rec.bytes).await?;
        let waveform = rec.waveform.map(|w| w.into_iter().take(messenger_media::descriptor::MAX_WAVEFORM).collect::<Vec<u8>>());
        let meta = AttachmentMeta { kind: rec.kind, mime, duration_ms: rec.duration_ms, waveform, thumb: None, dim: None };
        let result = self.send_attachment(to, &path, caption, TextFormat::Plain, Some(meta), None, PhotoQuality::Sd, None, None).await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&dir).await;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_attachment(
        &self,
        to: &str,
        path: &Path,
        caption: Option<&str>,
        caption_format: TextFormat,
        meta_override: Option<AttachmentMeta>,
        batch: Option<(&str, Option<u32>)>,
        quality: PhotoQuality,
        poster: Option<Poster>,
        // A forward: the envelope made once the file is up says so.
        fwd: Option<&messenger_core::Forwarded>,
    ) -> Result<MessageView> {
        let (placeholder, _, _) = self.start_attachment(to, path, caption, caption_format, meta_override, batch, quality, poster, fwd).await?;
        Ok(placeholder)
    }

    /// `send_attachment`, with the transfer of the upload and its run:
    /// the run ends once the message is out, or the upload stopped.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_attachment(
        &self,
        to: &str,
        path: &Path,
        caption: Option<&str>,
        caption_format: TextFormat,
        meta_override: Option<AttachmentMeta>,
        batch: Option<(&str, Option<u32>)>,
        quality: PhotoQuality,
        poster: Option<Poster>,
        fwd: Option<&messenger_core::Forwarded>,
    ) -> Result<(MessageView, String, tokio::task::JoinHandle<()>)> {
        let keys = self.session_keys().await?;
        let group = to.strip_prefix("group:").map(String::from);
        // A person in the home chat or a private one (`<key>@<server>`).
        let peer = match &group {
            Some(_) => None,
            None => Some(self.peer_addr(to).await?),
        };
        // Refuse early: no server, no upload; a file that cannot be sent
        // never shows as a message. A private chat's file, and one of a
        // group of a private server, goes to its server's blob server, or
        // nowhere.
        let server = match &group {
            Some(g) => crate::scopes::server_of_group(&self.store, g).await?,
            None => peer.as_ref().and_then(|p| p.server()).map(String::from),
        };
        self.media.upload_backend_on(&keys, server.as_deref()).await?;
        let meta = tokio::fs::metadata(path).await.map_err(|_| MessengerError::Io("err.file_not_found".into()))?;
        sendable(&meta)?;
        let source = path;
        let name = messenger_media::descriptor::safe_name(
            &path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        );
        // A photo picked was made smaller to its level as it was picked
        // (`photo_plan`): when that file is made already, it is what goes,
        // and the message is born with it (its name, type, size and
        // picture); a photo still being made is taken while the upload
        // prepares (`UploadJob::make_smaller`), and sending never waits.
        // One sent as it is leaves what was made of it.
        let picked_photo = meta_override.is_none() && fwd.is_none() && MediaKind::from_mime(messenger_media::descriptor::mime_for(&name)) == MediaKind::Image;
        let made_in = MadeIn::Folders(self.outgoing());
        let made = if picked_photo { Ahead::shared().take_ready(path, quality, &made_in).await } else { None };
        let (path, name, size) = match &made {
            Some(m) => (m.file.as_path(), messenger_media::descriptor::safe_name(&m.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()), m.bytes),
            None => (path, name, meta.len()),
        };
        let mut fields = serde_json::json!({
            "name": name,
            "mime": messenger_media::descriptor::mime_for(&name),
            "size": size,
            "kind": MediaKind::from_mime(messenger_media::descriptor::mime_for(&name)).as_str(),
            "local_path": path.to_string_lossy(),
        });
        if let Some(m) = meta_override {
            fields["kind"] = m.kind.as_str().into();
            fields["mime"] = m.mime.into();
            if let Some(d) = m.duration_ms {
                fields["duration_ms"] = d.into();
            }
            if let Some(w) = m.waveform {
                fields["waveform"] = serde_json::json!(w);
            }
            if let Some(t) = m.thumb.filter(|t| valid_thumb(t)) {
                fields["thumb"] = t.into();
            }
            if let Some((w, h)) = m.dim {
                fields["dim"] = serde_json::json!([w, h]);
            }
        }
        // A picture says how large it is shown, so the other side keeps
        // its place before the file is there; one sent in HD or as it is
        // says so, for the upload to make it smaller to that level or not
        // at all (`PhotoQuality::FIELD`; SD, the default, says nothing).
        if fields["kind"] == MediaKind::Image.as_str() {
            let dim = match made.as_ref().and_then(|m| m.dim) {
                Some(dim) => Some(dim),
                None => picture_size(path).await,
            };
            // Read already as the photo was picked: the message is born
            // with its preview.
            if fields.get("thumb").is_none() {
                if let Some(thumb) = Ahead::shared().thumb_of(path).await {
                    fields["thumb"] = thumb.into();
                }
            }
            if let Some((w, h)) = dim {
                fields["dim"] = serde_json::json!([w, h]);
            }
            if quality != PhotoQuality::Sd {
                fields[PhotoQuality::FIELD] = quality.as_str().into();
            }
        }
        // A video shows the frame the UI took, keeps its place and says
        // its length when the UI knew it (what the platform reads or
        // writes says it better, `UploadJob::transcode`). One sent in HD
        // or as it is says so, as a photo does: the upload writes it anew
        // at that level or not at all.
        if fields["kind"] == MediaKind::Video.as_str() {
            if quality != PhotoQuality::Sd {
                fields[PhotoQuality::FIELD] = quality.as_str().into();
            }
            if let Some(p) = poster {
                if let Some(d) = p.duration().filter(|_| fields.get("duration_ms").is_none()) {
                    fields["duration_ms"] = d.into();
                }
                let (thumb, dim) = tokio::task::spawn_blocking(move || of_poster(&p)).await.unwrap_or_default();
                if let Some(thumb) = thumb {
                    fields["thumb"] = thumb.into();
                }
                if let Some((w, h)) = dim {
                    fields["dim"] = serde_json::json!([w, h]);
                }
            }
        }
        // Files picked together stay together on the other side, in the
        // order they were picked.
        if let Some((b, pos)) = batch {
            fields["batch"] = b.into();
            if let Some(p) = pos {
                fields["pos"] = p.into();
            }
        }
        let placed = match (&group, &peer) {
            (Some(g), _) => self.groups().media_placeholder(&keys, g, fields, caption, caption_format).await,
            (None, Some(peer)) => self.dm.media_placeholder(&keys, peer, fields, caption, caption_format).await,
            (None, None) => Err(MessengerError::Invalid("no recipient".into())),
        };
        let queued = match placed {
            Ok(placeholder) => match self.media.queue_upload(path, &placeholder.chat_id, &placeholder.id).await {
                Ok(t) => Ok((placeholder, t)),
                Err(e) => {
                    let _ = self.dm.media_discard(&placeholder.id).await;
                    Err(e)
                }
            },
            Err(e) => Err(e),
        };
        let (placeholder, transfer) = match queued {
            Ok(q) => q,
            Err(e) => {
                // Not sent: the photo made of the source goes; the source stays picked.
                if made.is_some() {
                    drop_own_copy(&self.outgoing(), path).await;
                }
                return Err(e);
            }
        };
        // The upload names the photo made of it: nothing refers to the
        // app's copy of the source any more.
        if made.is_some() {
            drop_own_copy(&self.outgoing(), source).await;
        }
        let mut fields = placeholder.media.clone().unwrap_or_else(|| serde_json::json!({}));
        fields["transfer_id"] = serde_json::Value::String(transfer.id.clone());
        messenger_store::messages::set_media_json(&self.store, &placeholder.id, &fields.to_string()).await?;
        if let Some(f) = fwd {
            let mut kept = serde_json::json!({ messenger_core::envelope::FIELD_FWD: f });
            if caption_format.is_markdown() {
                kept[messenger_core::envelope::FIELD_FMT] = caption_format.name().into();
            }
            messenger_store::messages::set_placeholder_envelope(&self.store, &placeholder.id, &kept.to_string()).await?;
        }

        let job = self.upload_job(keys);
        let run = tokio::spawn(job.run(transfer.id.clone(), placeholder.id.clone(), placeholder.chat_id.clone()));
        Ok((self.dm.message(&placeholder.id).await?.unwrap_or(placeholder), transfer.id, run))
    }

    /// A copy of `path` named `name` in a folder of its own in `outgoing/`:
    /// a file the app owns, which its upload may remove.
    pub(crate) async fn own_copy_of(&self, path: &Path, name: &str) -> Result<PathBuf> {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = self.outgoing().join(format!("{stamp:x}"));
        tokio::fs::create_dir_all(&dir).await?;
        let dest = dir.join(name);
        let src = path.to_path_buf();
        let copied = {
            let dest = dest.clone();
            tokio::task::spawn_blocking(move || copy_to_new(&src, &dest)).await.map_err(|e| MessengerError::Io(e.to_string()))?
        };
        if let Err(e) = copied {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return Err(e.into());
        }
        Ok(dest)
    }

    /// Remove a copy `own_copy_of` made.
    pub(crate) async fn drop_own_copy(&self, path: &Path) {
        drop_own_copy(&self.outgoing(), path).await;
    }

    async fn descriptor_of(&self, message_id: &str) -> Result<(MessageView, MediaDescriptor)> {
        let m = self.dm.message(message_id).await?.ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        let d = descriptor_in(&m)?;
        Ok((m, d))
    }

    /// Path of the attachment on this device, if it is here: the original
    /// file for what we sent, the cache for what we received.
    pub async fn media_local_path(&self, message_id: &str) -> Result<Option<PathBuf>> {
        let Some(m) = self.dm.message(message_id).await? else { return Ok(None) };
        self.local_path_of(&m).await
    }

    /// `media_local_path` of a message read already.
    async fn local_path_of(&self, m: &MessageView) -> Result<Option<PathBuf>> {
        let Some(fields) = &m.media else { return Ok(None) };
        if let Some(p) = fields.get("local_path").and_then(|v| v.as_str()) {
            // What we received is only ever in the cache: a path elsewhere
            // came from the sender's envelope (rows kept before it was
            // dropped on receipt), not from a download of ours.
            let ours = m.direction != messenger_store::messages::DIR_IN || inside(self.media.cache_dir(), Path::new(p)).await;
            if ours && tokio::fs::metadata(p).await.map(|x| x.is_file()).unwrap_or(false) {
                return Ok(Some(PathBuf::from(p)));
            }
        }
        match MediaDescriptor::from_fields(fields) {
            Ok(d) => Ok(self.media.cached(&d).await),
            Err(_) => Ok(None),
        }
    }

    /// The file of `m` is here after all (in the cache, maybe under another
    /// name): a mark that it is gone goes, and the bubble is told.
    async fn found_here(&self, m: &MessageView) -> Result<()> {
        if m.media.as_ref().is_some_and(messenger_dm::media::is_gone) && self.dm.media_set_gone(&m.id, false).await? {
            let _ = self.ui.send(updated_event(&m.chat_id, &m.id));
        }
        Ok(())
    }

    /// Every server of `d` is one of the project's (a host of its manifest,
    /// the hosts a bridge carries among them) or one of mine. The servers
    /// of an attachment are the sender's word: one only the sender named
    /// learns the address of this device from the request, so it is asked
    /// only when the user says so.
    async fn known_servers(&self, d: &MediaDescriptor) -> Result<bool> {
        let (manifest, _) = self.relays.current_manifest().await?;
        let mut hosts = crate::net::project_hosts(&manifest);
        hosts.extend(self.media.servers().await?.iter().filter_map(|s| crate::net::host_of(&s.url)));
        Ok(d.servers.iter().all(|s| crate::net::host_of(s).is_some_and(|h| hosts.contains(&h))))
    }

    /// The attachment of a message is on a server neither of the project
    /// nor mine (`known_servers`): it is not fetched by itself, and the
    /// bubble says why. False for a message without one.
    pub async fn media_foreign_server(&self, message_id: &str) -> Result<bool> {
        // The fields alone: the rest of the view (a kilobyte) is not held
        // across the look at the servers.
        let Some(fields) = self.dm.message(message_id).await?.and_then(|m| m.media) else { return Ok(false) };
        match MediaDescriptor::from_fields(&fields) {
            Ok(d) => Ok(!self.known_servers(&d).await?),
            Err(_) => Ok(false),
        }
    }

    /// Fetch the attachment of a message. `manual = false` is the
    /// automatic path: it respects the size limit, earlier failures and a
    /// previous cancel, takes only the servers of the project and mine
    /// (`known_servers`), and answers `None` when it decides not to start.
    /// It never asks again for a file the servers no longer hold (the mark
    /// `FIELD_GONE` of the message); the user's own download does.
    ///
    /// The whole transfer is awaited: for those that need the file itself
    /// (a bot, the CLI, the bridge). The page starts it with
    /// `media_download_start` and follows its row.
    pub async fn media_download(&self, message_id: &str, manual: bool) -> Result<Option<PathBuf>> {
        match self.download_decided(message_id, manual).await? {
            Decided::Here(p) => Ok(Some(p)),
            Decided::NotStarted => Ok(None),
            Decided::Fetch(chat_id, d) => self.fetch_job().run(message_id.to_string(), chat_id, *d, manual).await,
        }
    }

    /// `media_download` for the page: it answers as soon as it is known
    /// what happens, and the transfer runs on in the background, told by
    /// the `transfer.progress` events of its row (a file gone, by the mark
    /// of its message). Only what is decided here, with what this device
    /// holds and no request to a server, is answered as an error: an
    /// unknown message, a descriptor that does not hold. A download of the
    /// message under way already (here, or started by this call before) is
    /// `Started` with no second one.
    pub async fn media_download_start(&self, message_id: &str, manual: bool) -> Result<DownloadStart> {
        Ok(self.start_download(message_id, manual).await?.0)
    }

    /// `media_download_start`, with the task of the transfer it started.
    async fn start_download(&self, message_id: &str, manual: bool) -> Result<(DownloadStart, Option<tokio::task::JoinHandle<()>>)> {
        let decided = self.download_decided(message_id, manual).await?;
        if let Decided::Here(p) = decided {
            return Ok((DownloadStart::Here(p), None));
        }
        // One under way, whoever started it: the page follows its row (the
        // automatic path would not start it, being under way).
        if let Some(t) = self.media.transfer_for_message(message_id, DIR_DOWN).await? {
            if [ST_QUEUED, ST_RUNNING, ST_WAITING_RETRY].contains(&t.status.as_str()) && self.media.run_alive(&t.id) {
                return Ok((DownloadStart::Started, None));
            }
        }
        let (chat_id, d) = match decided {
            Decided::Here(_) | Decided::NotStarted => return Ok((DownloadStart::NotStarted, None)),
            Decided::Fetch(chat_id, d) => (chat_id, d),
        };
        // Refused here, not in the task, where nobody would hear it.
        d.validate()?;
        // Until its run is registered, the task is known only here: a
        // second start meanwhile (a double tap) makes no second row.
        let Some(held) = Starting::take(self.media.cache_dir(), message_id) else {
            return Ok((DownloadStart::Started, None));
        };
        let job = self.fetch_job();
        let id = message_id.to_string();
        let run = tokio::spawn(async move {
            let _held = held;
            job.run(id, chat_id, *d, manual).await
        });
        let id = message_id.to_string();
        let task = tokio::spawn(async move {
            match run.await {
                Ok(Ok(_)) => {}
                // Its row and its events told the page already; a failure
                // before the row was made is told here only.
                Ok(Err(e)) => eprintln!("messenger media: the download of {id} ended: {e}"),
                Err(e) if e.is_panic() => eprintln!("messenger media: the download of {id} panicked"),
                Err(e) => eprintln!("messenger media: the download of {id} was stopped: {e}"),
            }
        });
        Ok((DownloadStart::Started, Some(task)))
    }

    /// What a download of `message_id` comes to, decided with what this
    /// device holds: the automatic path's limits (size, earlier failures
    /// and cancel, the servers it may ask, a blocked peer, a moderator, a
    /// file gone) and the file here already.
    async fn download_decided(&self, message_id: &str, manual: bool) -> Result<Decided> {
        let m = self.dm.message(message_id).await?.ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if let Some(p) = self.local_path_of(&m).await? {
            self.found_here(&m).await?;
            return Ok(Decided::Here(p));
        }
        if !manual && m.media.as_ref().is_some_and(messenger_dm::media::is_gone) {
            return Ok(Decided::NotStarted);
        }
        let d = descriptor_in(&m)?;
        if !manual {
            if d.size > AUTO_DOWNLOAD_BYTES || !self.media.may_auto_download(message_id).await? {
                return Ok(Decided::NotStarted);
            }
            if !self.known_servers(&d).await? {
                return Ok(Decided::NotStarted);
            }
            // Nothing is fetched on behalf of someone I block.
            if let Some(peer) = messenger_dm::DmPeer::of_chat(&m.chat_id) {
                if self.dm.is_blocked(&peer).await? {
                    return Ok(Decided::NotStarted);
                }
            }
            // Nor for what waits for a moderator: nothing of it is read
            // until one lets it through (a moderator fetches it by hand).
            if m.review == "pending" {
                return Ok(Decided::NotStarted);
            }
        }
        Ok(Decided::Fetch(m.chat_id, Box::new(d)))
    }

    /// The transfer of a message (upload for ours, download for theirs).
    pub async fn media_transfer(&self, message_id: &str) -> Result<Option<TransferView>> {
        match self.media.transfer_for_message(message_id, DIR_UP).await? {
            Some(t) => Ok(Some(t)),
            None => self.media.transfer_for_message(message_id, DIR_DOWN).await,
        }
    }

    /// The bubble and the list of transfers hear the row of a transfer as
    /// it is now: no run tells them what was done to it here.
    async fn tell(&self, transfer_id: &str) -> Result<()> {
        if let Some(t) = self.media.transfer(transfer_id).await? {
            UiSink(self.ui.clone()).progress(progress_of(&t));
        }
        Ok(())
    }

    /// A run pauses itself and tells it. A transfer whose run is gone is
    /// paused here: its bubble is told, and the placeholder of an upload
    /// says paused.
    pub async fn media_pause(&self, transfer_id: &str) -> Result<()> {
        if self.media.pause(transfer_id).await? != Paused::Here {
            return Ok(());
        }
        // A video being written anew stops at once.
        self.videos.stop(transfer_id);
        let Some(t) = self.media.transfer(transfer_id).await? else { return Ok(()) };
        UiSink(self.ui.clone()).progress(progress_of(&t));
        if let Some(mid) = t.message_id.as_deref().filter(|m| t.direction == DIR_UP && m.starts_with("local:")) {
            self.dm.media_set_status(mid, "paused", None).await?;
            let _ = self.ui.send(UiEvent {
                name: messenger_dm::UI_EVENT_DM_UPDATED.into(),
                payload: serde_json::json!({ "chat_id": t.chat_id, "message_id": mid }),
            });
        }
        Ok(())
    }

    /// An upload whose message went out before its row was told it is
    /// done: the row names that message, or a placeholder that is gone (its
    /// message took its place; the app ended before the row was told).
    /// Never cancelled nor sent again: its chunks are the message's.
    /// Marked done, where nothing runs it, and the bubble is told. Whether
    /// it is one.
    async fn settle_sent(&self, t: &TransferView) -> Result<bool> {
        let Some(named) = t.message_id.as_deref().filter(|_| t.direction == DIR_UP) else { return Ok(false) };
        if named.starts_with("local:") && self.dm.message(named).await?.is_some() {
            return Ok(false);
        }
        self.media.mark_published(&t.id, named).await?;
        self.tell(&t.id).await?;
        Ok(true)
    }

    /// A run cancels itself and tells it. A transfer nothing runs (paused,
    /// failed, or a photo still being made smaller) is cancelled here: its
    /// bubble and the list are told, and the placeholder of an upload goes.
    pub async fn media_cancel(&self, transfer_id: &str) -> Result<()> {
        let Some(t) = self.media.transfer(transfer_id).await? else { return Ok(()) };
        if self.settle_sent(&t).await? {
            return Ok(());
        }
        // The keys let the chunks of an upload go from a Blossom server too.
        let keys = self.session_keys().await.ok();
        let unsent = t.message_id.as_deref().filter(|m| t.direction == DIR_UP && t.status == "done" && m.starts_with("local:"));
        // Stored, but its message never went out: its chunks go too. The
        // media service decides on the row as it is then, not on this read:
        // only while it still names this placeholder.
        let outcome = if let Some(placeholder) = unsent {
            self.media.discard_unpublished(transfer_id, placeholder, keys.as_ref()).await?
        } else {
            self.media.cancel_with(transfer_id, keys.as_ref()).await?
        };
        // A run discards its placeholder itself; a transfer cancelled here
        // has nobody else to. Its message is read again: only a placeholder
        // that is one now goes.
        if outcome != Cancelled::Here {
            return Ok(());
        }
        // A video being written anew stops at once.
        self.videos.stop(transfer_id);
        self.tell(transfer_id).await?;
        if let Some(t) = self.media.transfer(transfer_id).await?.filter(|t| t.direction == DIR_UP) {
            if let Some(mid) = t.message_id.filter(|m| m.starts_with("local:")) {
                self.dm.media_discard(&mid).await?;
                // A copy the app made to send it has no use any more.
                if let Some(p) = t.local_path.as_deref() {
                    drop_own_copy(&self.outgoing(), Path::new(p)).await;
                }
                let _ = self.ui.send(UiEvent {
                    name: messenger_dm::UI_EVENT_DM_UPDATED.into(),
                    payload: serde_json::json!({ "chat_id": t.chat_id, "message_id": mid }),
                });
            }
        }
        Ok(())
    }

    /// The message or the chat of these transfers is being deleted: those
    /// that are not over are cancelled, so that nothing is left of them
    /// (chunks, folders, a row in the list). One that cannot be cancelled
    /// now is left; the list does not show it once its message is gone.
    async fn cancel_all(&self, list: Vec<TransferView>) {
        for t in list.into_iter().filter(|t| NOT_OVER.contains(&t.status.as_str())) {
            if let Err(e) = self.media_cancel(&t.id).await {
                eprintln!("messenger media: the transfer {} of a deleted message was not cancelled: {e}", t.id);
            }
        }
    }

    /// Before the message goes from this device: its transfers end.
    pub(crate) async fn cancel_transfers_of_message(&self, message_id: &str) {
        let mut list = Vec::new();
        for dir in [DIR_UP, DIR_DOWN] {
            if let Ok(Some(t)) = self.media.transfer_for_message(message_id, dir).await {
                list.push(t);
            }
        }
        self.cancel_all(list).await;
    }

    /// Before the chat goes from this device: the transfers of its messages end.
    pub(crate) async fn cancel_transfers_of_chat(&self, chat_id: &str) {
        let Ok(list) = self.media.active_transfers().await else { return };
        self.cancel_all(list.into_iter().filter(|t| t.chat_id.as_deref() == Some(chat_id)).collect()).await;
    }

    /// Continue a paused or failed transfer; one waiting for its next
    /// automatic attempt makes it now.
    pub async fn media_resume(&self, transfer_id: &str) -> Result<()> {
        let t = self.media.transfer(transfer_id).await?.ok_or_else(|| MessengerError::Invalid("unknown transfer".into()))?;
        // A row under way whose run is gone (the app was killed while the
        // CLI had the data folder open) is taken over by a new run.
        if (t.status == "running" || t.status == "queued") && self.media.run_alive(transfer_id) {
            return Ok(());
        }
        if t.status == "waiting_retry" && self.media.retry_now(transfer_id) {
            return Ok(());
        }
        let message_id = t.message_id.clone().ok_or_else(|| MessengerError::Invalid("transfer has no message".into()))?;
        if t.direction == DIR_UP {
            if self.settle_sent(&t).await? {
                return Ok(()); // already sent
            }
            let keys = self.session_keys().await?;
            self.upload_again(&t, &message_id, keys).await
        } else {
            self.download_again(&message_id).await
        }
    }

    /// The download of `message_id` runs again in the background, as the
    /// user asked for it: only the chunks not on disk yet are fetched. Its
    /// progress and its end are told by its events.
    async fn download_again(&self, message_id: &str) -> Result<()> {
        let m = self.dm.message(message_id).await?.ok_or_else(|| MessengerError::Invalid("unknown message".into()))?;
        if self.local_path_of(&m).await?.is_some() {
            return self.found_here(&m).await;
        }
        let d = descriptor_in(&m)?;
        let job = self.fetch_job();
        let message_id = message_id.to_string();
        tokio::spawn(async move {
            if let Err(e) = job.run(message_id.clone(), m.chat_id, d, true).await {
                eprintln!("messenger media: the download of {message_id} did not go on: {e}");
            }
        });
        Ok(())
    }

    /// The upload of `placeholder` runs again in the background: only the
    /// chunks not stored yet are sent.
    async fn upload_again(&self, t: &TransferView, placeholder: &str, keys: Keys) -> Result<()> {
        let chat_id = t.chat_id.clone().unwrap_or_default();
        self.dm.media_set_status(placeholder, "uploading", None).await?;
        let _ = self.ui.send(updated_event(&chat_id, placeholder));
        tokio::spawn(self.upload_job(keys).run(t.id.clone(), placeholder.to_string(), chat_id));
        Ok(())
    }

    /// Start `t` again in the background, as the user would: an upload
    /// whose message has not gone out (its placeholder is here), or a
    /// download as if the user asked for it. Not one that runs anywhere,
    /// nor an upload while no session gives the keys, nor one another
    /// identity left (its placeholder is not signed with the keys of this
    /// session). Whether it started.
    async fn take_up(&self, t: &TransferView) -> Result<bool> {
        if self.media.run_alive(&t.id) {
            return Ok(false);
        }
        let Some(message_id) = t.message_id.clone() else { return Ok(false) };
        if t.direction == DIR_UP {
            if !message_id.starts_with("local:") || self.settle_sent(t).await? {
                return Ok(false);
            }
            let Ok(keys) = self.session_keys().await else { return Ok(false) };
            let mine = self.dm.message(&message_id).await?.is_some_and(|m| m.sender_pubkey == keys.public_key().to_hex());
            if !mine {
                return Ok(false);
            }
            self.upload_again(t, &message_id, keys).await?;
            return Ok(true);
        }
        // A file in the cache already ends its row at once.
        let Ok((m, d)) = self.descriptor_of(&message_id).await else { return Ok(false) };
        let job = self.fetch_job();
        tokio::spawn(async move {
            if let Err(e) = job.run(message_id.clone(), m.chat_id, d, true).await {
                eprintln!("messenger media: the download of {message_id} did not go on: {e}");
            }
        });
        Ok(true)
    }

    /// Every transfer the user sees in the list of transfers: queued,
    /// running, waiting for its next attempt, paused or failed, whose
    /// message is still here (not one of a chat or a message deleted
    /// since). The newest first.
    pub async fn media_transfers(&self) -> Result<Vec<TransferView>> {
        let mut out = Vec::new();
        for t in self.media.active_transfers().await? {
            let Some(mid) = t.message_id.as_deref() else { continue };
            if messenger_store::messages::get(&self.store, mid).await?.is_some_and(|m| m.deleted_at.is_none()) {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// "Retry all": every transfer of the list that failed, or that the
    /// closing of the app paused, starts again (uploads whose message has
    /// not gone out, and downloads as if the user asked); one waiting for
    /// its next attempt makes it now. A pause the user made stays. Only
    /// those of `chat_id` when one is named (the button stands in the panel
    /// of one chat), else those of every chat. How many.
    pub async fn media_retry_failed(&self, chat_id: Option<&str>) -> Result<u32> {
        let mut n = 0;
        for t in self.media_transfers().await? {
            if chat_id.is_some_and(|c| t.chat_id.as_deref() != Some(c)) {
                continue;
            }
            let interrupted = t.status == ST_PAUSED && t.failure_reason.as_deref() == Some(REASON_INTERRUPTED);
            let started = if t.status == ST_WAITING_RETRY {
                self.media.retry_now(&t.id)
            } else if t.status == ST_FAILED || interrupted {
                self.take_up(&t).await?
            } else {
                false
            };
            n += u32::from(started);
        }
        Ok(n)
    }

    /// Transfers the closing of the app interrupted start again by
    /// themselves (`MediaService::interrupted`): an upload whose
    /// placeholder is still here, a download the user started. Never one
    /// the user paused, nor one another process runs. Called once a
    /// session runs; how many started.
    pub(crate) async fn resume_interrupted(&self) -> Result<u32> {
        let mut n = 0;
        for t in self.media.interrupted().await? {
            n += u32::from(self.take_up(&t).await?);
        }
        Ok(n)
    }

    /// The relays came back after none was connected: the network is back.
    /// A transfer waiting for its next attempt makes it now, and one whose
    /// automatic attempts ran out while the connection was lost starts
    /// again (`LOST_CONNECTION`). Other failures stay for the user.
    pub(crate) async fn media_network_back(&self) {
        let Ok(list) = self.media_transfers().await else { return };
        for t in list {
            if t.status == ST_WAITING_RETRY {
                self.media.retry_now(&t.id);
            } else if t.status == ST_FAILED && t.failure_reason.as_deref().is_some_and(|r| LOST_CONNECTION.contains(&r)) {
                let _ = self.take_up(&t).await;
            }
        }
    }

    /// Copy the attachment somewhere the user chose. A name chosen without
    /// an extension gets the file's own: a dialog may drop it, and a photo
    /// without it opens nowhere. The dialog asked about overwriting only
    /// the name it returned, so the name with the extension is written
    /// only when no file has it yet; else the copy goes to `dest` as chosen.
    pub async fn media_save_as(&self, message_id: &str, dest: &Path) -> Result<()> {
        let src = self
            .media_local_path(message_id)
            .await?
            .ok_or_else(|| MessengerError::Invalid("err.not_downloaded".into()))?;
        save_copy(&src, dest).await?;
        Ok(())
    }

    /// The attachment as a `data:` url for inline previews.
    /// A file the user picked, as the composer shows it before it is sent:
    /// its name, what it will be sent as, and a small picture as a `data:`
    /// url (up to `PICKED_INLINE_BYTES`; an SVG, which is shown no other
    /// way, up to `MAX_INLINE_BYTES`). A larger picture is never handed
    /// over whole: its tile asks for its preview (`photo_thumb`).
    /// The host checks first that the user did pick this path. A file that
    /// cannot be sent (over `MAX_SEND_BYTES`, empty, not a file) is refused
    /// here already.
    pub async fn picked(&self, path: &Path) -> Result<PickedView> {
        let name = messenger_media::descriptor::safe_name(
            &path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        );
        let mime = messenger_media::descriptor::mime_for(&name);
        let meta = tokio::fs::metadata(path).await.map_err(|_| MessengerError::Io("err.file_not_found".into()))?;
        sendable(&meta)?;
        let picture = matches!(mime, "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif" | "image/bmp")
            || inline_picture(mime);
        let inline = if inline_picture(mime) { MAX_INLINE_BYTES } else { PICKED_INLINE_BYTES };
        let preview = if picture && meta.is_file() && meta.len() <= inline {
            Some(format!("data:{mime};base64,{}", B64.encode(tokio::fs::read(path).await?)))
        } else {
            None
        };
        Ok(PickedView {
            path: path.to_string_lossy().into_owned(),
            name,
            kind: MediaKind::from_mime(mime).as_str().into(),
            mime: mime.into(),
            size: meta.len(),
            preview,
        })
    }

    /// A picked picture whole, as a `data:` url, for its editor: up to
    /// `MAX_INLINE_BYTES`, `None` for a larger one and for what is no
    /// picture. Asked for the one picture the user opens, never for every
    /// file of the tray (`picked`). The host checks the user picked it.
    pub async fn picked_whole(&self, path: &Path) -> Result<Option<String>> {
        let name = messenger_media::descriptor::safe_name(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let mime = messenger_media::descriptor::mime_for(&name);
        let meta = tokio::fs::metadata(path).await.map_err(|_| MessengerError::Io("err.file_not_found".into()))?;
        if !mime.starts_with("image/") || !meta.is_file() || meta.len() > MAX_INLINE_BYTES {
            return Ok(None);
        }
        Ok(Some(format!("data:{mime};base64,{}", B64.encode(tokio::fs::read(path).await?))))
    }

    pub async fn media_data_url(&self, message_id: &str) -> Result<Option<String>> {
        let Some(path) = self.media_local_path(message_id).await? else { return Ok(None) };
        let meta = tokio::fs::metadata(&path).await?;
        if meta.len() > MAX_INLINE_BYTES {
            return Err(MessengerError::Invalid("err.too_large_for_preview".into()));
        }
        let mime = self.media_mime(message_id).await?;
        if !passive(&mime) && !inline_picture(&mime) {
            return Ok(None);
        }
        let mut bytes = tokio::fs::read(&path).await?;
        // A circle an older Android sent: shown on Linux, the file untouched (messenger-media `webm`).
        if mime == "video/webm" {
            messenger_media::webm::clear_alpha_mode(&mut bytes);
        }
        Ok(Some(format!("data:{mime};base64,{}", B64.encode(bytes))))
    }

    /// The attachment of a message on this device and the type it is
    /// shown as, when a webview shows that type passively (`passive`):
    /// for the host to let the webview read the file by itself.
    pub async fn media_playable(&self, message_id: &str) -> Result<Option<(PathBuf, String)>> {
        let Some(path) = self.media_local_path(message_id).await? else { return Ok(None) };
        let mime = self.media_mime(message_id).await?;
        Ok(passive(&mime).then_some((path, mime)))
    }

    /// What a conversation shows of the attachment of a message that is
    /// on this device (`media_playable`): a large still picture as a copy
    /// made for showing (a JPEG in `display/` of the data folder, made
    /// once for the file as it is now, a few at a time: `PHOTO_SLOTS`),
    /// anything else as its own file. `tile`: the picture stands in a
    /// tile of an album beside others, and its copy is `TILE_SIDE` on the
    /// longer side; alone it is `DISPLAY_SIDE`. A webview that draws
    /// the files of an album of camera photos decodes every one of them
    /// whole, hundreds of megabytes of pixels for tiles; the viewer alone
    /// opens the file itself. Whatever fails, the file itself.
    pub async fn media_display(&self, message_id: &str, tile: bool) -> Result<Option<(PathBuf, String)>> {
        let Some((path, mime)) = self.media_playable(message_id).await? else { return Ok(None) };
        if !matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/webp") {
            return Ok(Some((path, mime)));
        }
        let Ok(meta) = tokio::fs::metadata(&path).await else { return Ok(Some((path, mime))) };
        let (side, as_is) = if tile { (TILE_SIDE, TILE_AS_IS_SIDE) } else { (DISPLAY_SIDE, DISPLAY_AS_IS_SIDE) };
        let small = picture_size(&path).await.is_none_or(|(w, h)| w.max(h) <= as_is);
        if small || meta.len() > messenger_avatar::MAX_INPUT_BYTES as u64 {
            return Ok(Some((path, mime)));
        }
        // The copy of `DISPLAY_SIDE` keeps the name it had before tiles had their own.
        let of = if tile { format!("\n{side}") } else { String::new() };
        let version = format!("{}\n{}\n{:?}{of}", path.to_string_lossy(), meta.len(), meta.modified().ok());
        let dir = self.config.data_dir().join("display");
        let copy = dir.join(format!("{}.jpg", messenger_avatar::sha256_hex(version.as_bytes())));
        let there = async |file: &Path| tokio::fs::metadata(file).await.is_ok_and(|m| m.is_file() && m.len() > 0);
        if there(&copy).await {
            return Ok(Some((copy, "image/jpeg".into())));
        }
        let Ok(_slot) = self.photo_slots.clone().acquire_owned().await else { return Ok(Some((path, mime))) };
        // Made while this one waited for its slot.
        if there(&copy).await {
            return Ok(Some((copy, "image/jpeg".into())));
        }
        let from = path.clone();
        let jpeg = tokio::task::spawn_blocking(move || display_jpeg(&std::fs::read(from).ok()?, side)).await.ok().flatten();
        let Some(jpeg) = jpeg else { return Ok(Some((path, mime))) };
        // Under another name first: a copy half written is never shown.
        let part = dir.join(format!("{}.part", messenger_avatar::sha256_hex(format!("{version}\n{message_id}").as_bytes())));
        let written = async {
            tokio::fs::create_dir_all(&dir).await?;
            tokio::fs::write(&part, &jpeg).await?;
            tokio::fs::rename(&part, &copy).await
        };
        if written.await.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
            return Ok(Some((path, mime)));
        }
        Ok(Some((copy, "image/jpeg".into())))
    }

    async fn media_mime(&self, message_id: &str) -> Result<String> {
        let m = self.dm.message(message_id).await?.and_then(|m| m.media);
        let mime = m.as_ref().and_then(|f| f.get("mime")).and_then(|v| v.as_str()).unwrap_or("application/octet-stream");
        Ok(base_mime(mime))
    }
}

/// A picture shown only from a `data:` url, which the page puts into an
/// `<img>` alone: SVG. An `<img>` draws an SVG as a still picture, with no
/// script and nothing fetched from outside (the secure static mode of the
/// engines), so a picture sent as SVG is a picture, not a broken file
/// (a user, 2026-12-18). Never `passive`: the server of the app on the
/// loopback and the asset protocol hand a file over as a document a
/// webview may open, where an SVG runs its scripts.
pub fn inline_picture(mime: &str) -> bool {
    mime == "image/svg+xml"
}

/// Types a webview renders passively: pictures, videos, sounds; never
/// HTML or SVG (`inline_picture`).
pub fn passive(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif" | "image/bmp"
            | "video/mp4" | "video/webm" | "video/quicktime"
            | "audio/mpeg" | "audio/ogg" | "audio/wav" | "audio/mp4" | "audio/flac" | "audio/webm"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_core::PubKey;
    use messenger_core::MessengerConfig;
    use messenger_store::media as transfers;
    use messenger_store::messages::{self, NewMessage};
    use messenger_testkit::MemorySecretStore;
    use std::sync::Arc;

    async fn runtime(cfg: &MessengerConfig, secrets: &Arc<MemorySecretStore>) -> MessengerRuntime {
        let rt = MessengerRuntime::start(cfg.clone(), secrets.clone()).await.unwrap();
        rt.relays().set_silent(true).await.unwrap();
        crate::servers::use_veydan_offline(&rt).await;
        rt
    }

    /// The placeholder of an upload, as the chat shows it while it runs.
    async fn placeholder(rt: &MessengerRuntime, n: i64) -> String {
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap();
        let id = format!("local:test-{n}");
        let m = NewMessage {
            id: id.clone(),
            chat_id: chat.id,
            wire_id: None,
            direction: messages::DIR_OUT.into(),
            status: messages::STATUS_UPLOADING.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "a".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: n,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some("{}".into()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        id
    }

    /// An upload of `path` for `placeholder`, its row in `status`.
    async fn upload(rt: &MessengerRuntime, path: &Path, placeholder: &str, status: &str) -> String {
        let t = rt.media.queue_upload(path, "dm:x", placeholder).await.unwrap();
        transfers::set_status(&rt.store, &t.id, status, None).await.unwrap();
        t.id
    }

    #[test]
    fn a_pasted_file_is_named_by_what_it_is() {
        let png = messenger_avatar::png_of_rgba(1, 1, &[0, 0, 0, 255]).unwrap();
        assert_eq!(pasted_name(None, &png), "image.png");
        assert_eq!(pasted_name(Some("Screenshot 1.bmp"), &png), "Screenshot 1.png", "the bytes say what it is");
        assert_eq!(pasted_name(Some("../../evil.exe"), &png), "_.._evil.png");
        assert_eq!(pasted_name(Some("report.pdf"), b"%PDF-1.7"), "report.pdf");
        assert_eq!(pasted_name(None, b"%PDF-1.7"), "file");
        assert_eq!(pasted_name(Some(""), b"plain"), "file");
    }

    #[tokio::test]
    async fn pasted_bytes_land_in_outgoing_and_are_picked_from_there() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let png = messenger_avatar::png_of_rgba(2, 2, &[200; 16]).unwrap();

        let path = rt.import_pasted(Some("clip"), &png).await.unwrap();
        assert!(path.starts_with(cfg.data_dir().join("outgoing")), "{path:?}");
        let picked = rt.picked(&path).await.unwrap();
        assert_eq!((picked.name.as_str(), picked.kind.as_str(), picked.mime.as_str()), ("clip.png", "image", "image/png"));
        assert!(picked.preview.is_some(), "a picture shows in the composer");

        let shot = rt.import_clipboard_picture(3, 1, vec![9; 12]).await.unwrap();
        assert_eq!(shot.file_name().unwrap(), "image.png");
        assert_eq!(std::fs::read(&shot).unwrap()[..4], [0x89, b'P', b'N', b'G']);

        let refused = |r: Result<PathBuf>| match r {
            Err(MessengerError::Invalid(code)) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(rt.import_pasted(None, b"").await), "err.file_empty");
        assert_eq!(refused(rt.import_pasted(None, &vec![0; MAX_PASTE_BYTES as usize + 1]).await), "err.file_too_large");
        assert_eq!(refused(rt.import_clipboard_picture(20_000, 20_000, vec![]).await), "err.file_too_large");
    }

    #[tokio::test]
    async fn outgoing_keeps_what_is_named_and_what_is_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let png = messenger_avatar::png_of_rgba(1, 1, &[1, 2, 3, 255]).unwrap();
        let forgotten = rt.import_pasted(None, &png).await.unwrap();
        let sent = rt.import_pasted(Some("kept.png"), &png).await.unwrap();
        // A message names the second one, as a sent file's row does.
        let folder = sent.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned();
        sqlx::query("INSERT INTO msg_transfers (id, direction, local_path, file_name, mime, size, status, created_at, updated_at) VALUES ('t', 'up', ?, 'kept.png', 'image/png', 1, 'done', 0, 0)")
            .bind(sent.to_string_lossy().into_owned())
            .execute(rt.store().pool())
            .await
            .unwrap();
        assert!(folder.len() > 4);

        assert_eq!(rt.sweep_outgoing(std::time::SystemTime::now()).await.unwrap(), 0, "a fresh folder stays");
        let later = std::time::SystemTime::now() + OUTGOING_KEEP + std::time::Duration::from_secs(60);
        assert_eq!(rt.sweep_outgoing(later).await.unwrap(), 1);
        assert!(!forgotten.exists(), "never sent, nothing names it: gone");
        assert!(sent.exists(), "named by a transfer: kept");
    }

    /// The message of an upload went out and the app ended before its row
    /// was told: the row names a placeholder that is gone. A cancel never
    /// removes the chunks of the message, and a resume never sends it
    /// again: the transfer is done.
    #[tokio::test]
    async fn an_upload_whose_message_went_out_is_never_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();

        let mut sent = Vec::new();
        for n in 0..2 {
            let ph = placeholder(&rt, n).await;
            sent.push(upload(&rt, &path, &ph, transfers::ST_PAUSED).await);
            messages::delete(&rt.store, &ph).await.unwrap();
        }
        // The row names the message itself, but could not be marked done
        // as it went out.
        for n in 0..2 {
            sent.push(upload(&rt, &path, &format!("msg-{n}"), transfers::ST_RUNNING).await);
        }
        rt.media_cancel(&sent[0]).await.unwrap();
        rt.media_resume(&sent[1]).await.unwrap();
        rt.media_cancel(&sent[2]).await.unwrap();
        rt.media_resume(&sent[3]).await.unwrap();
        for id in &sent {
            assert_eq!(rt.media.transfer(id).await.unwrap().unwrap().status, "done");
        }

        // One whose placeholder is there is cancelled, placeholder and all.
        let ph = placeholder(&rt, 2).await;
        let id = upload(&rt, &path, &ph, transfers::ST_PAUSED).await;
        rt.media_cancel(&id).await.unwrap();
        assert_eq!(rt.media.transfer(&id).await.unwrap().unwrap().status, "cancelled");
        assert!(rt.dm.message(&ph).await.unwrap().is_none());
        rt.shutdown().await;
    }

    /// What we received is a file of ours only inside the cache: a path the
    /// sender wrote into its envelope, kept in a row from before such
    /// fields were dropped on receipt, leads nowhere.
    #[tokio::test]
    async fn a_received_attachment_is_never_a_file_outside_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let cache = rt.media.cache_dir().to_path_buf();
        let secret = dir.path().join("id_ed25519");
        tokio::fs::write(&secret, b"secret").await.unwrap();
        let next_to_cache = cache.parent().unwrap().join("leak.txt");
        tokio::fs::write(&next_to_cache, b"secret").await.unwrap();
        let fetched = cache.join("a".repeat(64)).join("cat.png");
        tokio::fs::create_dir_all(fetched.parent().unwrap()).await.unwrap();
        tokio::fs::write(&fetched, b"cat").await.unwrap();

        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap();
        let row = |id: &str, direction: &str, path: &Path| NewMessage {
            id: id.into(),
            chat_id: chat.id.clone(),
            wire_id: None,
            direction: direction.into(),
            status: if direction == messages::DIR_IN { messages::STATUS_RECEIVED } else { messages::STATUS_SENT }.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 1,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(
                serde_json::json!({ "name": "cat.png", "mime": "image/png", "size": 3, "kind": "image", "local_path": path.to_string_lossy() })
                    .to_string(),
            ),
        };
        let cases = [
            ("in-elsewhere", messages::DIR_IN, secret.clone(), false),
            ("in-climbs-out", messages::DIR_IN, cache.join("..").join("leak.txt"), false),
            ("in-cache", messages::DIR_IN, fetched.clone(), true),
            ("out-picked", messages::DIR_OUT, secret.clone(), true),
        ];
        for (id, direction, path, here) in &cases {
            messages::insert(&rt.store, &row(id, direction, path)).await.unwrap();
            assert_eq!(rt.media_local_path(id).await.unwrap().is_some(), *here, "{id}");
        }
        #[cfg(unix)]
        {
            let link = cache.join("link.png");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            messages::insert(&rt.store, &row("in-link", messages::DIR_IN, &link)).await.unwrap();
            assert!(rt.media_local_path("in-link").await.unwrap().is_none(), "a link out of the cache");
        }
        assert!(rt.media_data_url("in-elsewhere").await.unwrap().is_none());
        rt.shutdown().await;
    }

    /// A picture sent as SVG shows as a picture: a `data:` url for an
    /// `<img>`, never a file the webview reads by itself.
    #[tokio::test]
    async fn an_svg_is_shown_from_a_data_url_only() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let svg = rt.media.cache_dir().join("c".repeat(64)).join("logo.svg");
        tokio::fs::create_dir_all(svg.parent().unwrap()).await.unwrap();
        tokio::fs::write(&svg, b"<svg xmlns='http://www.w3.org/2000/svg'/>").await.unwrap();
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap();
        let m = NewMessage {
            id: "in-svg".into(),
            chat_id: chat.id,
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 1,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(
                serde_json::json!({ "name": "logo.svg", "mime": "image/svg+xml", "size": 41, "kind": "image", "local_path": svg.to_string_lossy() })
                    .to_string(),
            ),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        let url = rt.media_data_url("in-svg").await.unwrap().expect("a data url");
        assert!(url.starts_with("data:image/svg+xml;base64,"), "{url}");
        assert!(rt.media_playable("in-svg").await.unwrap().is_none(), "never a file for the webview");
        assert!(!passive("image/svg+xml") && !passive("text/html"));
        rt.shutdown().await;
    }

    /// An upload the CLI ran beside the app, and the CLI was killed: no run
    /// is left anywhere. A pause marks it paused here, and its bubble and
    /// its placeholder are told.
    #[tokio::test]
    async fn an_upload_whose_run_is_gone_is_paused_here() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();
        let ph = placeholder(&rt, 0).await;
        let id = upload(&rt, &path, &ph, transfers::ST_RUNNING).await;
        let mut events = rt.ui.subscribe();

        rt.media_pause(&id).await.unwrap();
        assert_eq!(rt.media.transfer(&id).await.unwrap().unwrap().status, "paused");
        assert_eq!(rt.dm.message(&ph).await.unwrap().unwrap().status, "paused");
        let mut told = Vec::new();
        while let Ok(ev) = events.try_recv() {
            told.push((ev.name, ev.payload["status"].as_str().map(String::from)));
        }
        assert!(told.contains(&(UI_EVENT_TRANSFER.to_string(), Some("paused".into()))), "{told:?}");
        assert!(told.iter().any(|(name, _)| name == messenger_dm::UI_EVENT_DM_UPDATED), "{told:?}");
        rt.shutdown().await;
    }

    /// Started beside another process with the data folder (the CLI): the
    /// placeholder of an upload it runs goes on, every other one pauses,
    /// also one whose transfer was never queued.
    #[tokio::test]
    async fn beside_another_process_only_its_uploads_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = runtime(&cfg, &secrets).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();
        // Killed before its upload was queued.
        let lost = placeholder(&rt, 0).await;
        // One the other process runs now, and one whose run is gone.
        let (theirs, gone) = (placeholder(&rt, 1).await, placeholder(&rt, 2).await);
        let running = upload(&rt, &path, &theirs, transfers::ST_RUNNING).await;
        upload(&rt, &path, &gone, transfers::ST_RUNNING).await;
        rt.shutdown().await;

        // The other process holds the data folder and the run of `running`.
        let media_dir = cfg.data_dir().join("media");
        let folder = std::fs::File::open(media_dir.join("transfers.lock")).unwrap();
        folder.lock_shared().unwrap();
        let run = messenger_media::runs::take(&media_dir, &running).await.unwrap().unwrap();

        let rt = runtime(&cfg, &secrets).await;
        let status = async |id: &str| rt.dm.message(id).await.unwrap().unwrap().status;
        assert_eq!(status(&theirs).await, "uploading", "its run lives there");
        assert_eq!(status(&gone).await, "paused");
        assert_eq!(status(&lost).await, "paused", "nothing runs it");
        drop(run);
        rt.shutdown().await;
    }

    /// Reads the blobs of a memory backend as a server would hand them out.
    struct MemFetch(MemoryBackend);

    #[async_trait::async_trait]
    impl messenger_media::download::BlobFetcher for MemFetch {
        async fn fetch(&self, url: &str, _max: u64) -> Result<Option<Vec<u8>>> {
            Ok(url.rsplit('/').next().and_then(|sha| self.0.get(sha)))
        }
    }

    use messenger_media::MemoryBackend;

    /// Its files go to `backend` and come from there; any peer may get them.
    fn use_memory(rt: &mut MessengerRuntime, backend: &MemoryBackend) {
        rt.dm().set_gate(false);
        rt.media = rt.media.clone().with_backend(Arc::new(backend.clone()), Arc::new(MemFetch(backend.clone())));
    }

    /// A session with a new identity.
    async fn with_session(rt: &MessengerRuntime) {
        crate::testing::log_in(rt).await;
        assert!(rt.refresh_signer().await.unwrap());
    }

    /// Wait (up to thirty seconds, far beyond what a busy runner needs)
    /// until `check` holds.
    async fn until(mut check: impl AsyncFnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while !check().await {
            assert!(tokio::time::Instant::now() < deadline, "the condition never held");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    async fn status_of(rt: &MessengerRuntime, transfer: &str) -> String {
        rt.media.transfer(transfer).await.unwrap().unwrap().status
    }

    /// A picture of `w` by `h` with fine detail, so that it takes room.
    fn picture(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, (x.wrapping_mul(y) >> 3) as u8]))
    }

    fn transfer_of(m: &MessageView) -> String {
        m.media.as_ref().and_then(|f| f["transfer_id"].as_str()).unwrap().to_string()
    }

    /// Row 138 of §11 of internal/pq-plan.md, round 2: a file whose
    /// message could not be sealed for want of the word of the relays is
    /// refused before anything is uploaded — no row, no transfer, nothing
    /// on the server. Before the change the upload ran first and the
    /// refusal came with the message, the blob left behind.
    #[tokio::test]
    async fn a_file_that_cannot_be_sealed_is_refused_before_its_upload() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        // A device with the secret of its account, and no relay to say
        // anything of the peer.
        let nsec = messenger_identity::keys::nsec(&Keys::generate());
        rt.identity().import_nsec(&nsec).await.unwrap();
        rt.identity().pq_install([9u8; 32], 1).await.unwrap();
        assert!(rt.refresh_signer().await.unwrap());
        let peer = Keys::generate().public_key().to_hex();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, vec![7u8; 4096]).unwrap();

        let refused = rt.dm_send_file(&peer, &file, None, None, PhotoQuality::Sd).await;
        assert!(matches!(&refused, Err(MessengerError::Invalid(code)) if code == messenger_dm::PEER_KEY_UNKNOWN), "{refused:?}");
        assert!(rt.media.active_transfers().await.unwrap().is_empty(), "no upload was started");
        assert!(backend.is_empty(), "nothing reached the server");
        assert_eq!(messenger_store::messages::count_all(rt.store()).await.unwrap(), 0, "no row of it");

        // The relays said that the peer has no record: the file goes.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        messenger_store::settings::set(rt.store(), &format!("{}{peer}", crate::pqkeys::KEY_NONE), &now.to_string()).await.unwrap();
        let ph = rt.dm_send_file(&peer, &file, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        assert!(!backend.is_empty());
        rt.shutdown().await;
    }

    /// A video goes with the frame the UI took, written anew as a small
    /// JPEG, with its size and the length the UI knew (no transcoder here:
    /// the file as it is); a frame that is no picture is left out.
    #[tokio::test]
    async fn a_video_goes_with_its_frame() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let video = dir.path().join("trip.mp4");
        std::fs::write(&video, vec![7u8; 4096]).unwrap();
        let mut frame = Vec::new();
        image::DynamicImage::ImageRgb8(picture(640, 360))
            .write_to(&mut std::io::Cursor::new(&mut frame), image::ImageFormat::Jpeg)
            .unwrap();
        let poster = Poster { jpeg: B64.encode(&frame), width: 1920, height: 1080, duration_ms: Some(12_345) };

        let ph = rt.dm_send_file_with(&peer, &video, None, TextFormat::Plain, None, PhotoQuality::Sd, Some(poster)).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!(m["kind"].as_str(), Some("video"));
        assert_eq!(m["dim"], serde_json::json!([1920, 1080]));
        let thumb = B64.decode(m["thumb"].as_str().expect("a preview")).unwrap();
        assert_ne!(thumb, frame, "written anew");
        assert_eq!(messenger_avatar::upright_size(&thumb), Some((160, 90)));
        assert_eq!(m["duration_ms"].as_u64(), Some(12_345), "the length the UI knew goes with it");

        let bad = Poster { jpeg: B64.encode(b"<svg onload=alert(1)>"), width: 0, height: 5, duration_ms: Some(0) };
        let ph = rt.dm_send_file_with(&peer, &video, None, TextFormat::Plain, None, PhotoQuality::Sd, Some(bad)).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert!(m.get("thumb").is_none() && m.get("dim").is_none() && m.get("duration_ms").is_none(), "{m}");
        rt.shutdown().await;
    }

    /// Files picked together say their place among them: each goes when
    /// its upload ends, the receiver lays the album out by it.
    #[tokio::test]
    async fn a_file_of_a_batch_says_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, vec![7u8; 4096]).unwrap();

        let ph = rt.dm_send_file_with(&peer, &file, None, TextFormat::Plain, Some(("b1234567", Some(2))), PhotoQuality::Sd, None).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["batch"].as_str(), m["pos"].as_u64()), (Some("b1234567"), Some(2)), "{m}");

        let ph = rt.dm_send_file(&peer, &file, None, Some("b1234567"), PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        assert!(sent(&rt, &t).await.get("pos").is_none(), "no place said, none sent");
        rt.shutdown().await;
    }

    /// A blob server of mine of the home set at the address of `backend`:
    /// a file of a home chat found there goes again as its chunks.
    async fn mine_at(rt: &MessengerRuntime, backend: &MemoryBackend) {
        let row = transfers::ServerRow {
            id: "mine".into(),
            kind: transfers::KIND_BLOSSOM.into(),
            url: backend.base.clone(),
            bucket: None,
            region: None,
            access_key: None,
            priority: 1,
            enabled: true,
            source: "user".into(),
            created_at: 0,
            updated_at: 0,
            server_id: None,
        };
        transfers::upsert_server(&rt.store, &row).await.unwrap();
    }

    /// The same file picked again, under another name and with words of
    /// its own, goes as a new message of the chunks the server holds: the
    /// upload of the app (`dm_send_file`, its job, the message out) sends
    /// nothing, the message names the same chunks, key and server under the
    /// name of the file picked, and nothing is removed.
    #[tokio::test]
    async fn the_same_file_picked_again_goes_as_its_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        mine_at(&rt, &backend).await;
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let film = dir.path().join("film.mp4");
        std::fs::write(&film, (0..300_000u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>()).unwrap();

        let ph = rt.dm_send_file(&peer, &film, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let first = sent(&rt, &t).await;
        let puts = *backend.put_calls.lock().unwrap();
        assert!(puts > 0);

        let again = dir.path().join("again.mp4");
        std::fs::copy(&film, &again).unwrap();
        let ph = rt.dm_send_file(&peer, &again, Some("once more"), None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let second = sent(&rt, &t).await;
        assert_eq!(*backend.put_calls.lock().unwrap(), puts, "nothing went up");
        for field in ["chunks", "key", "iv", "servers", "sha256", "size"] {
            assert_eq!(second[field], first[field], "{field}");
        }
        assert_eq!((second["name"].as_str(), second["caption"].as_str()), (Some("again.mp4"), Some("once more")));
        assert_eq!(*backend.delete_calls.lock().unwrap(), 0);
        rt.shutdown().await;
    }

    /// A file fetched from another's message is known from the time of that
    /// message: the same bytes sent from here go as its chunks.
    #[tokio::test]
    async fn a_file_fetched_from_a_message_goes_again_as_its_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        mine_at(&rt, &backend).await;
        with_session(&rt).await;
        let keys = rt.identity().load_keys().await.unwrap();
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 241) as u8).collect();
        // Their upload: stored, and named by no message of mine.
        let theirs = dir.path().join("theirs.src");
        std::fs::write(&theirs, &bytes).unwrap();
        let blob = rt.media.queue_upload(&theirs, "dm:x", "x").await.unwrap();
        let mut d = rt.media.run_upload(&blob.id, &keys, None, &UiSink(rt.ui.clone())).await.unwrap().unwrap();
        d.name = "theirs.bin".into();
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 - 3600;
        let m = NewMessage {
            id: "in-1".into(),
            chat_id: chat,
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: at,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(serde_json::to_string(&d).unwrap()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        let none = transfers::known_files(&rt.store, d.size as i64, 0, 0).await.unwrap();
        assert!(none.is_empty(), "not known before it is fetched");

        rt.media_download("in-1", true).await.unwrap().unwrap();
        let fetched = transfers::known_files(&rt.store, d.size as i64, i64::MAX, at).await.unwrap();
        assert_eq!(fetched.len(), 1, "known as fetched, from the time of its message");
        assert!(transfers::known_files(&rt.store, d.size as i64, i64::MAX, at + 1).await.unwrap().is_empty());

        let puts = *backend.put_calls.lock().unwrap();
        let mine = dir.path().join("mine.bin");
        std::fs::write(&mine, &bytes).unwrap();
        let peer = Keys::generate().public_key().to_hex();
        let ph = rt.dm_send_file(&peer, &mine, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let out = sent(&rt, &t).await;
        assert_eq!(*backend.put_calls.lock().unwrap(), puts, "nothing went up");
        assert_eq!(out["chunks"], serde_json::to_value(&d.chunks).unwrap());
        assert_eq!(out["name"].as_str(), Some("mine.bin"));
        rt.shutdown().await;
    }

    /// The message that took the place of the placeholder of `transfer`.
    async fn sent(rt: &MessengerRuntime, transfer: &str) -> serde_json::Value {
        let id = rt.media.transfer(transfer).await.unwrap().unwrap().message_id.unwrap();
        assert!(!id.starts_with("local:"), "the message went out");
        rt.dm.message(&id).await.unwrap().unwrap().media.unwrap()
    }

    /// A file saved under a name without an extension keeps its own; one
    /// saved under another extension is the user's choice.
    #[tokio::test]
    async fn save_as_keeps_the_extension_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();

        let file = dir.path().join("notes.txt");
        tokio::fs::write(&file, b"hello").await.unwrap();
        let ph = rt.dm_send_file(&peer, &file, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let id = rt.media.transfer(&t).await.unwrap().unwrap().message_id.unwrap();

        rt.media_save_as(&id, &dir.path().join("bare")).await.unwrap();
        assert_eq!(tokio::fs::read(dir.path().join("bare.txt")).await.unwrap(), b"hello");
        assert!(!dir.path().join("bare").exists());
        rt.media_save_as(&id, &dir.path().join("chosen.md")).await.unwrap();
        assert!(dir.path().join("chosen.md").exists() && !dir.path().join("chosen.md.txt").exists());

        // The dialog confirmed only "taken": a "taken.txt" already there
        // stays as it was, and the copy goes to the name as chosen.
        tokio::fs::write(dir.path().join("taken.txt"), b"old").await.unwrap();
        rt.media_save_as(&id, &dir.path().join("taken")).await.unwrap();
        assert_eq!(tokio::fs::read(dir.path().join("taken.txt")).await.unwrap(), b"old");
        assert_eq!(tokio::fs::read(dir.path().join("taken")).await.unwrap(), b"hello");
        // The name the dialog returned is overwritten: it asked about that one.
        tokio::fs::write(dir.path().join("taken"), b"older").await.unwrap();
        rt.media_save_as(&id, &dir.path().join("taken")).await.unwrap();
        assert_eq!(tokio::fs::read(dir.path().join("taken")).await.unwrap(), b"hello");
        rt.shutdown().await;
    }

    #[test]
    fn a_name_without_extension_takes_the_one_of_the_source() {
        let src = Path::new("/c/abc/photo.jpg");
        assert_eq!(messenger_media::download::with_source_extension(Path::new("/d/pic"), src), Path::new("/d/pic.jpg"));
        assert_eq!(messenger_media::download::with_source_extension(Path::new("/d/pic.png"), src), Path::new("/d/pic.png"));
        assert_eq!(messenger_media::download::with_source_extension(Path::new("/d/pic"), Path::new("/c/abc/noext")), Path::new("/d/pic"));
    }

    /// A photo is made smaller before its upload (the preparing stage) to
    /// the level asked for: in SD (the default) a JPEG of at most 1280 on
    /// its longer side, in HD of at most 2560 (one within HD's bounds goes
    /// as it is), in Full as it is; its size on the wire. A file over
    /// 1 GiB is refused at the pick and at the send, before anything
    /// shows.
    #[tokio::test]
    async fn a_photo_goes_at_the_level_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();

        let big = dir.path().join("holiday.png");
        picture(1600, 1200).save(&big).unwrap();
        let big_len = std::fs::metadata(&big).unwrap().len();
        let mut events = rt.ui_events();
        let ph = rt.dm_send_file(&peer, &big, Some("sea"), None, PhotoQuality::Sd).await.unwrap();
        let fields = ph.media.clone().unwrap();
        assert!(fields.get("quality").is_none() && fields.get("original").is_none(), "SD says nothing: {fields}");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["mime"].as_str()), (Some("holiday.jpg"), Some("image/jpeg")));
        assert_eq!(m["dim"], serde_json::json!([1280, 960]));
        assert!(m["size"].as_u64().unwrap() < big_len);
        // Its preview goes with it: a small JPEG within the limit.
        let thumb = m["thumb"].as_str().expect("a preview");
        assert!(valid_thumb(thumb));
        assert_eq!(messenger_avatar::upright_size(&B64.decode(thumb).unwrap()), Some((160, 120)));
        let local = PathBuf::from(m["local_path"].as_str().unwrap());
        assert!(local.starts_with(cfg.data_dir().join("outgoing")), "{local:?}");
        assert_eq!(std::fs::metadata(&local).unwrap().len(), m["size"].as_u64().unwrap());
        assert!(big.exists(), "the picked file stays");

        let mut told = Vec::new();
        while let Ok(ev) = events.try_recv() {
            if ev.name == UI_EVENT_TRANSFER && ev.payload["transfer_id"] == t.as_str() {
                let p: Progress = serde_json::from_value(ev.payload).unwrap();
                told.push(p);
            }
        }
        let stages: Vec<TransferStage> = told.iter().map(|p| p.stage).collect();
        assert_eq!(stages.first(), Some(&TransferStage::Preparing), "{stages:?}");
        let publishing = told.iter().find(|p| p.stage == TransferStage::Publishing).expect("a publishing event");
        assert_eq!(publishing.message_id.as_deref(), Some(ph.id.as_str()), "about the placeholder");
        assert_eq!(told.last().unwrap().status, "done");
        assert_eq!(told.last().unwrap().file_name, "holiday.jpg");

        // HD: within its side and file, as it is.
        assert!(big_len <= PHOTO_HD_MAX_BYTES, "the fixture is within HD: {big_len}");
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Hd).await.unwrap();
        assert_eq!(ph.media.as_ref().unwrap()["quality"], "hd", "the level is kept with the upload");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("holiday.png"), Some(big_len)));
        assert_eq!(m["dim"], serde_json::json!([1600, 1200]));
        assert!(m.get("quality").is_none(), "the level is not on the message: {m}");

        // HD of a photo over its side: a JPEG of 2560.
        let huge_photo = dir.path().join("panorama.png");
        picture(2800, 2100).save(&huge_photo).unwrap();
        let huge_len = std::fs::metadata(&huge_photo).unwrap().len();
        let ph = rt.dm_send_file(&peer, &huge_photo, None, None, PhotoQuality::Hd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["mime"].as_str()), (Some("panorama.jpg"), Some("image/jpeg")));
        assert_eq!(m["dim"], serde_json::json!([PHOTO_HD_SIDE, 1920]));
        assert!(m["size"].as_u64().unwrap() < huge_len);

        // Full: the file as it is, however large.
        let ph = rt.dm_send_file(&peer, &huge_photo, None, None, PhotoQuality::Full).await.unwrap();
        assert_eq!(ph.media.as_ref().unwrap()["quality"], "full");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("panorama.png"), Some(huge_len)));
        assert_eq!(m["dim"], serde_json::json!([2800, 2100]));

        // A small photo needs nothing: it goes as it is, its size told.
        let small = dir.path().join("icon.jpg");
        picture(64, 48).save(&small).unwrap();
        let ph = rt.dm_send_file(&peer, &small, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["dim"].clone()), (Some("icon.jpg"), serde_json::json!([64, 48])));

        // Over the limit: refused before anything shows.
        let huge = dir.path().join("huge.bin");
        std::fs::File::create(&huge).unwrap().set_len(MAX_SEND_BYTES + 1).unwrap();
        let too_large = |e: MessengerError| assert_eq!(short_reason(&e), "err.file_too_large");
        too_large(rt.picked(&huge).await.unwrap_err());
        let chat = format!("dm:{peer}");
        let before = rt.dm.messages(&chat, None, 100).await.unwrap().len();
        too_large(rt.dm_send_file(&peer, &huge, None, None, PhotoQuality::Sd).await.unwrap_err());
        assert_eq!(rt.dm.messages(&chat, None, 100).await.unwrap().len(), before, "no placeholder came and went");
        rt.shutdown().await;
    }

    /// The upload of a photo an app before the levels wrote and the closing
    /// of the app interrupted goes on after the update at the level it was
    /// sent with: `original: true` as it is (Full), nothing in SD.
    #[tokio::test]
    async fn an_upload_of_an_older_app_goes_on_at_its_level() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        // The identity is here, the session not yet (as before an unlock).
        crate::testing::log_in(&rt).await;
        let keys = rt.identity().load_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let big = dir.path().join("holiday.png");
        picture(1600, 1200).save(&big).unwrap();
        let big_len = std::fs::metadata(&big).unwrap().len();

        // The fields as the older app wrote them, the row as its end left it.
        let mut up = Vec::new();
        for original in [Some(true), None] {
            let mut fields = serde_json::json!({ "name": "holiday.png", "mime": "image/png", "size": big_len, "kind": "image", "dim": [1600, 1200] });
            if let Some(o) = original {
                fields["original"] = o.into();
            }
            let ph = rt.dm.media_placeholder(&keys, &peer, fields, None, messenger_core::TextFormat::Plain).await.unwrap();
            let t = rt.media.queue_upload(&big, &ph.chat_id, &ph.id).await.unwrap();
            transfers::set_status(&rt.store, &t.id, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();
            up.push(t.id);
        }

        assert!(rt.refresh_signer().await.unwrap(), "the session starts");
        until(async || status_of(&rt, &up[0]).await == "done").await;
        until(async || status_of(&rt, &up[1]).await == "done").await;
        let full = sent(&rt, &up[0]).await;
        assert_eq!((full["name"].as_str(), full["size"].as_u64()), (Some("holiday.png"), Some(big_len)), "original: true goes as it is");
        let sd = sent(&rt, &up[1]).await;
        assert_eq!((sd["name"].as_str(), sd["dim"].clone()), (Some("holiday.jpg"), serde_json::json!([PHOTO_SIDE, 960])), "nothing: SD");
        rt.shutdown().await;
    }

    /// Photos are made smaller a few at a time (`PHOTO_SLOTS`): one that
    /// finds no slot stays in the preparing stage, its file untouched,
    /// until one is free.
    #[tokio::test]
    async fn photos_are_made_smaller_a_few_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let big = dir.path().join("album.png");
        picture(1600, 1200).save(&big).unwrap();

        // Every slot is taken, as by the other photos of an album.
        let taken = rt.photo_slots.clone().acquire_many_owned(PHOTO_SLOTS as u32).await.unwrap();
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let waiting = rt.media.transfer(&t).await.unwrap().unwrap();
        assert_eq!(waiting.status, "queued");
        assert_eq!(waiting.stage, TransferStage::Preparing, "it waits in the preparing stage");
        assert_eq!(waiting.local_path.as_deref(), Some(big.to_string_lossy().as_ref()), "not made smaller yet");

        drop(taken);
        until(async || status_of(&rt, &t).await == "done").await;
        assert_eq!(sent(&rt, &t).await["name"].as_str(), Some("album.jpg"));
        rt.shutdown().await;
    }

    /// What a camera writes into its file besides the picture.
    const SHOT: &[u8] = b"N 48 51 30 E 2 17 40 2021:03:01 10:00:00 VeydanCam";

    /// A camera's JPEG of `w` by `h`: an EXIF block (`SHOT` among its
    /// bytes, the picture upright) right after the start of the file.
    fn shot_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut jpeg = Vec::new();
        picture(w, h).write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).unwrap();
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0".to_vec();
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

    /// A photo sent as it is (Full) goes without what its file tells of
    /// the shot: the same picture written beside in `outgoing/`, under its
    /// own name, is what goes up and what the message names; the user's
    /// file is never touched. A photo within its level in SD goes so too.
    #[tokio::test]
    async fn a_photo_sent_as_it_is_goes_without_its_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");

        let source = shot_jpeg(2000, 1500);
        assert!(holds(&source, SHOT));
        for (name, quality, bytes) in [("IMG_20210301_101500.jpg", PhotoQuality::Full, source.clone()), ("small.jpg", PhotoQuality::Sd, shot_jpeg(640, 480))] {
            let file = dir.path().join(name);
            std::fs::write(&file, &bytes).unwrap();
            let ph = rt.dm_send_file(&peer, &file, None, None, quality).await.unwrap();
            let t = transfer_of(&ph);
            until(async || status_of(&rt, &t).await == "done").await;
            let m = sent(&rt, &t).await;
            let local = PathBuf::from(m["local_path"].as_str().unwrap());
            assert!(local.starts_with(&outgoing), "{name}: a file of the app goes, not the user's: {local:?}");
            let went = std::fs::read(&local).unwrap();
            assert!(!holds(&went, SHOT), "{name}: nothing of the shot");
            assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some(name), Some(went.len() as u64)), "its own name, the size of what went");
            assert!((went.len() as u64) < bytes.len() as u64);
            let (a, b) = (image::load_from_memory(&bytes).unwrap().to_rgb8(), image::load_from_memory(&went).unwrap().to_rgb8());
            assert!(a == b, "{name}: the same pixels");
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{name}: the user's file is as it was");
            assert!(m["thumb"].is_string(), "{name}: its preview");
        }
        rt.shutdown().await;
    }

    /// The previews of an album are never decoded all at once: a photo
    /// sent as it is waits for a photo slot (`PHOTO_SLOTS`) as one made
    /// smaller does, so an album of camera photos holds a few of them
    /// decoded, not all. A photo read as it was picked brings its preview
    /// with it: its message is born with it, and nothing is decoded again.
    #[tokio::test]
    async fn the_previews_of_an_album_wait_for_their_turn() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();

        // Picked: read once, in its turn; its tile has the preview.
        let picked = dir.path().join("picked.jpg");
        std::fs::write(&picked, shot_jpeg(2000, 1500)).unwrap();
        let tile = rt.photo_thumb(&picked, PhotoQuality::Full).await.expect("the tile's preview");
        assert!(tile.starts_with("data:image/jpeg;base64,"));

        // Every slot is taken, as by the other photos of an album.
        let taken = rt.photo_slots.clone().acquire_many_owned(PHOTO_SLOTS as u32).await.unwrap();
        let ph = rt.dm_send_file(&peer, &picked, None, None, PhotoQuality::Full).await.unwrap();
        assert_eq!(ph.media.as_ref().unwrap()["thumb"].as_str(), tile.strip_prefix("data:image/jpeg;base64,"), "born with the preview read at the pick");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        assert!(!holds(&std::fs::read(sent(&rt, &t).await["local_path"].as_str().unwrap()).unwrap(), SHOT), "the clean copy made at the pick went");

        // Never read here: it waits for a slot, undecoded, the file as it was.
        let late = dir.path().join("late.jpg");
        std::fs::write(&late, shot_jpeg(1800, 1200)).unwrap();
        let ph = rt.dm_send_file(&peer, &late, None, None, PhotoQuality::Full).await.unwrap();
        assert!(ph.media.as_ref().unwrap().get("thumb").is_none());
        let t = transfer_of(&ph);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let waiting = rt.media.transfer(&t).await.unwrap().unwrap();
        assert_eq!((waiting.status.as_str(), waiting.stage), ("queued", TransferStage::Preparing), "it waits in the preparing stage");
        assert_eq!(waiting.local_path.as_deref(), Some(late.to_string_lossy().as_ref()));
        drop(taken);
        until(async || status_of(&rt, &t).await == "done").await;
        assert!(sent(&rt, &t).await["thumb"].is_string());
        rt.shutdown().await;
    }

    /// A conversation shows a large picture from a copy made for showing
    /// (`DISPLAY_SIDE`), made once for the file as it is; a picture within
    /// `DISPLAY_AS_IS_SIDE` (every photo sent in SD) from its own file.
    /// In a tile of an album the copy is smaller (`TILE_SIDE`), and a
    /// photo sent in SD has one too. The viewer's address is always the
    /// file itself. An old copy goes with the sweep.
    #[tokio::test]
    async fn a_large_picture_is_shown_from_a_copy_made_for_showing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let display = cfg.data_dir().join("display");

        let big = dir.path().join("big.jpg");
        std::fs::write(&big, shot_jpeg(3000, 2000)).unwrap();
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let id = rt.media.transfer(&t).await.unwrap().unwrap().message_id.unwrap();
        let (file, _) = rt.media_playable(&id).await.unwrap().unwrap();
        let (shown, mime) = rt.media_display(&id, false).await.unwrap().unwrap();
        assert!(shown.starts_with(&display) && mime == "image/jpeg", "{shown:?}");
        assert_ne!(shown, file);
        assert_eq!(messenger_avatar::upright_size(&std::fs::read(&shown).unwrap()), Some((DISPLAY_SIDE, 853)));
        // Asked again: the same copy, not made again.
        let made_at = std::fs::metadata(&shown).unwrap().modified().unwrap();
        assert_eq!(rt.media_display(&id, false).await.unwrap().unwrap().0, shown);
        assert_eq!(std::fs::metadata(&shown).unwrap().modified().unwrap(), made_at);
        assert_eq!(std::fs::read_dir(&display).unwrap().count(), 1);
        // In a tile of an album: a smaller copy of its own, made once too.
        let (tile, mime) = rt.media_display(&id, true).await.unwrap().unwrap();
        assert!(tile.starts_with(&display) && tile != shown && mime == "image/jpeg", "{tile:?}");
        assert_eq!(messenger_avatar::upright_size(&std::fs::read(&tile).unwrap()), Some((TILE_SIDE, 427)));
        assert_eq!(rt.media_display(&id, true).await.unwrap().unwrap().0, tile);
        assert_eq!(std::fs::read_dir(&display).unwrap().count(), 2);

        // SD: the file that went is within the bound, and is shown itself.
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let id = rt.media.transfer(&t).await.unwrap().unwrap().message_id.unwrap();
        let (file, _) = rt.media_playable(&id).await.unwrap().unwrap();
        assert_eq!(rt.media_display(&id, false).await.unwrap().unwrap().0, file);
        // …and in a tile from a copy: a tile shows a quarter of its pixels.
        let (tile, _) = rt.media_display(&id, true).await.unwrap().unwrap();
        assert!(tile.starts_with(&display), "{tile:?}");
        assert_eq!(messenger_avatar::upright_size(&std::fs::read(&tile).unwrap()), Some((TILE_SIDE, 427)));

        // A picture within the bound of a tile is shown in one from its own file.
        let little = dir.path().join("little.jpg");
        std::fs::write(&little, shot_jpeg(800, 600)).unwrap();
        let ph = rt.dm_send_file(&peer, &little, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let id = rt.media.transfer(&t).await.unwrap().unwrap().message_id.unwrap();
        let (file, _) = rt.media_playable(&id).await.unwrap().unwrap();
        assert_eq!(rt.media_display(&id, true).await.unwrap().unwrap().0, file);

        let now = std::time::SystemTime::now();
        assert_eq!(sweep_display(&display, now).await, 0, "a fresh copy stays");
        assert_eq!(sweep_display(&display, now + DISPLAY_KEEP + std::time::Duration::from_secs(60)).await, 3);
        assert_eq!(sweep_display(&dir.path().join("none"), now).await, 0);
        rt.shutdown().await;
    }

    /// A picked picture is handed to the composer whole only when it is
    /// small; a camera's photo is not (its tile asks for its preview), and
    /// the editor asks for the one it opens.
    #[tokio::test]
    async fn a_large_picked_photo_never_crosses_to_the_page_whole() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let small = dir.path().join("small.png");
        picture(64, 64).save(&small).unwrap();
        let big = dir.path().join("big.jpg");
        std::fs::write(&big, shot_jpeg(3000, 2000)).unwrap();
        assert!(std::fs::metadata(&big).unwrap().len() > PICKED_INLINE_BYTES);

        assert!(rt.picked(&small).await.unwrap().preview.is_some_and(|p| p.starts_with("data:image/png;base64,")));
        let view = rt.picked(&big).await.unwrap();
        assert_eq!((view.kind.as_str(), view.preview), ("image", None));
        assert!(rt.picked_whole(&big).await.unwrap().is_some_and(|p| p.starts_with("data:image/jpeg;base64,")));
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"text").unwrap();
        assert_eq!(rt.picked_whole(&notes).await.unwrap(), None);
        rt.shutdown().await;
    }

    /// A copy the app made to send a file (a pick on Android) goes once
    /// nothing refers to it: when a photo made smaller takes its place,
    /// and when its upload is cancelled. A file picked where it is stays.
    #[tokio::test]
    async fn a_copy_the_app_made_goes_once_nothing_refers_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");

        // As `messenger_media_import` copies a `content://` pick.
        let copy = outgoing.join("1a2b").join("IMG_1.png");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        picture(1600, 1200).save(&copy).unwrap();
        let ph = rt.dm_send_file(&peer, &copy, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let local = PathBuf::from(sent(&rt, &t).await["local_path"].as_str().unwrap().to_string());
        assert!(local.exists(), "the photo made smaller stays: the message shows it");
        assert!(!copy.parent().unwrap().exists(), "the full-size copy went");

        // A cancelled upload leaves nothing of its copy.
        let copy = outgoing.join("3c4d").join("notes.bin");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, b"0123456789").unwrap();
        let ph = placeholder(&rt, 7).await;
        let id = upload(&rt, &copy, &ph, transfers::ST_PAUSED).await;
        rt.media_cancel(&id).await.unwrap();
        assert_eq!(status_of(&rt, &id).await, "cancelled");
        assert!(!copy.parent().unwrap().exists(), "the copy went with the upload");

        // Never a file the user picked where it is.
        let picked = dir.path().join("mine.bin");
        std::fs::write(&picked, b"0123456789").unwrap();
        let ph = placeholder(&rt, 8).await;
        let id = upload(&rt, &picked, &ph, transfers::ST_PAUSED).await;
        rt.media_cancel(&id).await.unwrap();
        assert!(picked.exists(), "the user's file stays");
        rt.shutdown().await;
    }

    /// The app closed while files went: once a session runs again, an
    /// upload whose placeholder is here and a download the user started go
    /// on by themselves. A pause the user made stays, and so does a download
    /// the automatic path started, until "retry all" takes it up.
    #[tokio::test]
    async fn interrupted_transfers_go_on_by_themselves_once_a_session_runs() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        // The identity is here, the session not yet (as before an unlock).
        crate::testing::log_in(&rt).await;
        let keys = rt.identity().load_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let path = dir.path().join("notes.bin");
        tokio::fs::write(&path, vec![7u8; 300_000]).await.unwrap();

        // Two uploads: one the closing of the app paused, one the user did.
        let mut up = Vec::new();
        for _ in 0..2 {
            let fields = serde_json::json!({ "name": "notes.bin", "mime": "application/octet-stream", "size": 300_000, "kind": "file" });
            let ph = rt.dm.media_placeholder(&keys, &peer, fields, None, messenger_core::TextFormat::Plain).await.unwrap();
            let t = rt.media.queue_upload(&path, &ph.chat_id, &ph.id).await.unwrap();
            rt.dm.media_set_status(&ph.id, "paused", None).await.unwrap();
            up.push((ph.id, t.id));
        }
        transfers::set_status(&rt.store, &up[0].1, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();
        transfers::set_status(&rt.store, &up[1].1, transfers::ST_PAUSED, None).await.unwrap();

        // Two files the peer sent: the user started the download of one,
        // the automatic path that of the other; the closing of the app
        // paused both.
        let chat = messenger_store::chats::ensure_dm(&rt.store, peer.as_hex(), None).await.unwrap().id;
        let mut down = Vec::new();
        for (n, manual) in [(0, true), (1, false)] {
            let theirs = dir.path().join(format!("theirs-{n}.bin"));
            tokio::fs::write(&theirs, vec![n as u8; 200_000]).await.unwrap();
            let blob = rt.media.queue_upload(&theirs, "dm:x", "x").await.unwrap();
            let d = rt.media.run_upload(&blob.id, &keys, None, &UiSink(rt.ui.clone())).await.unwrap().unwrap();
            let id = format!("in-{n}");
            let m = NewMessage {
                id: id.clone(),
                chat_id: chat.clone(),
                wire_id: None,
                direction: messages::DIR_IN.into(),
                status: messages::STATUS_RECEIVED.into(),
                content_type: messages::CT_MEDIA.into(),
                text: None,
                envelope_json: "{}".into(),
                sender_pubkey: peer.as_hex().to_string(),
                reply_to_id: None,
                target_id: None,
                created_at: n,
                is_hidden: false,
                outbox_local_id: None,
                media_json: Some(serde_json::to_string(&d).unwrap()),
            };
            messages::insert(&rt.store, &m).await.unwrap();
            let row = transfers::TransferRow {
                id: format!("down-{n}"),
                direction: DIR_DOWN.into(),
                message_id: Some(id.clone()),
                chat_id: Some(chat.clone()),
                local_path: None,
                file_name: d.name.clone(),
                mime: d.mime.clone(),
                size: d.size as i64,
                sha256: Some(d.sha256.clone()),
                status: transfers::ST_PAUSED.into(),
                done_bytes: 0,
                attempts: 0,
                failure_reason: Some(transfers::REASON_INTERRUPTED.into()),
                state_json: if manual { r#"{"manual":true}"# } else { "{}" }.into(),
                created_at: 0,
                updated_at: 0,
            };
            transfers::insert_transfer(&rt.store, &row).await.unwrap();
            down.push((id, row.id));
        }

        assert!(rt.refresh_signer().await.unwrap(), "the session starts");
        until(async || status_of(&rt, &up[0].1).await == "done").await;
        until(async || status_of(&rt, &down[0].1).await == "done").await;
        assert!(rt.dm.message(&up[0].0).await.unwrap().is_none(), "its message took the place of the placeholder");
        assert!(rt.media_local_path(&down[0].0).await.unwrap().is_some());
        let paused = rt.media.transfer(&up[1].1).await.unwrap().unwrap();
        assert_eq!((paused.status.as_str(), paused.failure_reason), ("paused", None), "the user's pause stays");
        assert_eq!(rt.dm.message(&up[1].0).await.unwrap().unwrap().status, "paused");
        assert_eq!(status_of(&rt, &down[1].1).await, "paused", "started by itself, it waits to be seen");

        // "Retry all" takes up what the closing paused, never the user's pause.
        assert_eq!(rt.media_retry_failed(None).await.unwrap(), 1);
        until(async || status_of(&rt, &down[1].1).await == "done").await;
        assert_eq!(status_of(&rt, &up[1].1).await, "paused");
        let listed: Vec<String> = rt.media_transfers().await.unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(listed, [up[1].1.clone()], "only what is not over is listed");
        rt.shutdown().await;
    }

    /// A small file the sender keeps on a server of their own is not
    /// fetched by itself: the server would learn this device's address.
    /// One on a server of the project, or on one of mine, is.
    #[tokio::test]
    async fn only_the_servers_of_the_project_and_mine_are_asked_by_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        crate::testing::log_in(&rt).await;
        let keys = rt.identity().load_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let chat = messenger_store::chats::ensure_dm(&rt.store, peer.as_hex(), None).await.unwrap().id;
        let (manifest, _) = rt.relays.current_manifest().await.unwrap();
        let project = manifest.media.first().expect("the manifest names a media server").url.clone();

        let received = async |n: u8, servers: Vec<String>| {
            let theirs = dir.path().join(format!("theirs-{n}.bin"));
            tokio::fs::write(&theirs, vec![n; 2_000]).await.unwrap();
            let blob = rt.media.queue_upload(&theirs, "dm:x", "x").await.unwrap();
            let mut d = rt.media.run_upload(&blob.id, &keys, None, &UiSink(rt.ui.clone())).await.unwrap().unwrap();
            d.servers = servers;
            let id = format!("in-{n}");
            let m = NewMessage {
                id: id.clone(),
                chat_id: chat.clone(),
                wire_id: None,
                direction: messages::DIR_IN.into(),
                status: messages::STATUS_RECEIVED.into(),
                content_type: messages::CT_MEDIA.into(),
                text: None,
                envelope_json: "{}".into(),
                sender_pubkey: peer.as_hex().to_string(),
                reply_to_id: None,
                target_id: None,
                created_at: n as i64,
                is_hidden: false,
                outbox_local_id: None,
                media_json: Some(serde_json::to_string(&d).unwrap()),
            };
            messages::insert(&rt.store, &m).await.unwrap();
            id
        };
        let theirs = received(1, vec!["https://media.stranger.example/b".into()]).await;
        let mixed = received(2, vec![format!("{project}/b"), "https://media.stranger.example/b".into()]).await;
        let ours = received(3, vec![format!("{project}/b")]).await;
        let mine = received(4, vec!["https://blobs.mine.example".into()]).await;

        for id in [&theirs, &mixed, &mine] {
            assert_eq!(rt.media_download(id, false).await.unwrap(), None, "{id}");
            assert!(rt.media_foreign_server(id).await.unwrap(), "{id}");
            assert!(rt.media.transfer_for_message(id, DIR_DOWN).await.unwrap().is_none(), "{id}: nothing started");
        }
        assert!(!rt.media_foreign_server(&ours).await.unwrap());
        assert!(rt.media_download(&ours, false).await.unwrap().is_some(), "the project's server is asked by itself");

        // A server I added is one of mine.
        rt.media_server_put(MediaServerInput { kind: "blossom".into(), url: "https://blobs.mine.example".into(), ..Default::default() })
            .await
            .unwrap();
        assert!(!rt.media_foreign_server(&mine).await.unwrap());
        assert!(rt.media_download(&mine, false).await.unwrap().is_some());
        // By hand, the sender's own server is asked too.
        assert!(rt.media_download(&theirs, true).await.unwrap().is_some());
        rt.shutdown().await;
    }

    /// Nothing of what waits for a moderator is fetched by itself: a
    /// moderator fetches it by hand, and once it is let through it comes
    /// by itself like any other.
    #[tokio::test]
    async fn what_waits_for_a_moderator_is_not_fetched_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        crate::testing::log_in(&rt).await;
        let keys = rt.identity().load_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let chat = messenger_store::chats::ensure_dm(&rt.store, peer.as_hex(), None).await.unwrap().id;
        let (manifest, _) = rt.relays.current_manifest().await.unwrap();
        let project = manifest.media.first().expect("the manifest names a media server").url.clone();
        let received = async |n: u8| {
            let theirs = dir.path().join(format!("theirs-{n}.bin"));
            tokio::fs::write(&theirs, vec![n; 2_000]).await.unwrap();
            let blob = rt.media.queue_upload(&theirs, "dm:x", "x").await.unwrap();
            let mut d = rt.media.run_upload(&blob.id, &keys, None, &UiSink(rt.ui.clone())).await.unwrap().unwrap();
            d.servers = vec![format!("{project}/b")];
            let id = format!("in-{n}");
            let m = NewMessage {
                id: id.clone(),
                chat_id: chat.clone(),
                wire_id: None,
                direction: messages::DIR_IN.into(),
                status: messages::STATUS_RECEIVED.into(),
                content_type: messages::CT_MEDIA.into(),
                text: None,
                envelope_json: "{}".into(),
                sender_pubkey: peer.as_hex().to_string(),
                reply_to_id: None,
                target_id: None,
                created_at: n as i64,
                is_hidden: false,
                outbox_local_id: None,
                media_json: Some(serde_json::to_string(&d).unwrap()),
            };
            messages::insert(&rt.store, &m).await.unwrap();
            messages::set_review(&rt.store, &id, messages::REVIEW_PENDING).await.unwrap();
            id
        };
        let held = received(1).await;
        let freed = received(2).await;
        for id in [&held, &freed] {
            assert_eq!(rt.media_download(id, false).await.unwrap(), None, "{id}: waits, nothing is read of it");
            assert!(rt.media.transfer_for_message(id, DIR_DOWN).await.unwrap().is_none(), "{id}: nothing started");
        }
        // Let through: fetched by itself, as any other.
        messages::set_review(&rt.store, &freed, messages::REVIEW_APPROVED).await.unwrap();
        assert!(rt.media_download(&freed, false).await.unwrap().is_some());
        // Still waiting: a moderator fetches it by hand.
        assert!(rt.media_download(&held, true).await.unwrap().is_some());
        rt.shutdown().await;
    }

    /// A transfer that waits for its next attempt makes it as soon as the
    /// network is back, not when its wait is over.
    #[tokio::test]
    async fn a_transfer_waiting_for_its_next_attempt_makes_it_when_the_network_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        // Waits of an hour: done while it waits is done because the network
        // came back, however slow the runner. With the waits of the product
        // (5 s for the first) a busy runner reached the end of the wait
        // before the test saw the transfer done.
        rt.media = rt.media.clone().with_retry_delays(vec![std::time::Duration::from_secs(3600); 3]);
        with_session(&rt).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, vec![1u8; 1000]).await.unwrap();
        // The storage answers nothing but "try again" until the network is back.
        *backend.flaky_puts.lock().unwrap() = u32::MAX;

        let ph = rt.dm_send_file(&Keys::generate().public_key().to_hex(), &path, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "waiting_retry").await;
        let waits = rt.media.transfer(&t).await.unwrap().unwrap().retry_at_ms.unwrap();
        *backend.flaky_puts.lock().unwrap() = 0;
        rt.media_network_back().await;
        until(async || status_of(&rt, &t).await == "done").await;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        assert!(now < waits, "made before its wait was over");
        rt.shutdown().await;
    }

    /// The `transfer.progress` events waiting in `events`: transfer and status.
    fn progress_told(events: &mut broadcast::Receiver<UiEvent>) -> Vec<(String, String)> {
        let mut told = Vec::new();
        while let Ok(ev) = events.try_recv() {
            if ev.name == UI_EVENT_TRANSFER {
                let p: Progress = serde_json::from_value(ev.payload).unwrap();
                told.push((p.transfer_id, p.status));
            }
        }
        told
    }

    /// A download row of the message `message_id` in `chat`, in `status`.
    async fn download_row(rt: &MessengerRuntime, id: &str, message_id: &str, chat: &str, status: &str) {
        let row = transfers::TransferRow {
            id: id.into(),
            direction: DIR_DOWN.into(),
            message_id: Some(message_id.into()),
            chat_id: Some(chat.into()),
            local_path: None,
            file_name: "f.bin".into(),
            mime: "application/octet-stream".into(),
            size: 10,
            sha256: Some("0".repeat(64)),
            status: status.into(),
            done_bytes: 0,
            attempts: 1,
            failure_reason: Some("err.not_found".into()),
            state_json: "{}".into(),
            created_at: 0,
            updated_at: 0,
        };
        transfers::insert_transfer(&rt.store, &row).await.unwrap();
    }

    /// A received file in `chat`.
    async fn received(rt: &MessengerRuntime, id: &str, chat: &str) {
        let m = NewMessage {
            id: id.into(),
            chat_id: chat.into(),
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 1,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some("{}".into()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
    }

    /// A cancel of a transfer nothing runs (a paused upload, a failed
    /// download) is told to the bubble and the list, as one a run
    /// cancels is; so is an upload found sent, which is done.
    #[tokio::test]
    async fn a_cancel_where_nothing_runs_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();
        let ph = placeholder(&rt, 0).await;
        let up = upload(&rt, &path, &ph, transfers::ST_PAUSED).await;
        download_row(&rt, "down-0", "in-0", "dm:x", transfers::ST_FAILED).await;
        let gone = placeholder(&rt, 1).await;
        let sent = upload(&rt, &path, &gone, transfers::ST_PAUSED).await;
        messages::delete(&rt.store, &gone).await.unwrap();
        let mut events = rt.ui.subscribe();

        rt.media_cancel(&up).await.unwrap();
        rt.media_cancel("down-0").await.unwrap();
        rt.media_cancel(&sent).await.unwrap();
        let told = progress_told(&mut events);
        assert!(told.contains(&(up.clone(), "cancelled".into())), "{told:?}");
        assert!(told.contains(&("down-0".into(), "cancelled".into())), "{told:?}");
        assert!(told.contains(&(sent.clone(), "done".into())), "{told:?}");
        rt.shutdown().await;
    }

    /// The list of transfers shows none whose message is gone; deleting a
    /// chat or a message cancels its transfers.
    #[tokio::test]
    async fn the_transfers_of_a_deleted_chat_or_message_end() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        // Delete for me tells my other devices: it needs a session.
        crate::testing::log_in(&rt).await;
        assert!(rt.refresh_signer().await.unwrap());
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();
        let ph = placeholder(&rt, 0).await;
        let chat = rt.dm.message(&ph).await.unwrap().unwrap().chat_id;
        let up = rt.media.queue_upload(&path, &chat, &ph).await.unwrap().id;
        transfers::set_status(&rt.store, &up, transfers::ST_FAILED, Some("err.network")).await.unwrap();
        received(&rt, "in-0", &chat).await;
        download_row(&rt, "down-0", "in-0", &chat, transfers::ST_FAILED).await;
        received(&rt, "in-1", &chat).await;
        download_row(&rt, "down-1", "in-1", &chat, transfers::ST_PAUSED).await;
        // Its chat was deleted before transfers ended with it.
        download_row(&rt, "down-2", "in-2", "dm:gone", transfers::ST_FAILED).await;
        let listed = async || rt.media_transfers().await.unwrap().into_iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(listed().await.len(), 3, "not one whose message is gone");

        rt.dm_delete("in-1", false).await.unwrap();
        assert_eq!(status_of(&rt, "down-1").await, "cancelled");
        assert_eq!(listed().await.len(), 2);

        rt.chat_delete(&chat).await.unwrap();
        assert_eq!(status_of(&rt, &up).await, "cancelled");
        assert_eq!(status_of(&rt, "down-0").await, "cancelled");
        assert!(listed().await.is_empty());
        assert_eq!(rt.media_retry_failed(None).await.unwrap(), 0);
        rt.shutdown().await;
    }

    /// The automatic attempts of an upload ran out while the connection
    /// was lost: it starts again by itself when the network is back. One
    /// that failed for another reason waits for the user.
    #[tokio::test]
    async fn an_upload_failed_offline_goes_on_when_the_network_is_back() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let keys = rt.session_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let path = dir.path().join("notes.bin");
        tokio::fs::write(&path, vec![7u8; 1000]).await.unwrap();
        let mut up = Vec::new();
        for reason in ["err.network", "err.timeout", "err.file_changed"] {
            let fields = serde_json::json!({ "name": "notes.bin", "mime": "application/octet-stream", "size": 1000, "kind": "file" });
            let ph = rt.dm.media_placeholder(&keys, &peer, fields, None, messenger_core::TextFormat::Plain).await.unwrap();
            let t = rt.media.queue_upload(&path, &ph.chat_id, &ph.id).await.unwrap();
            transfers::set_status(&rt.store, &t.id, transfers::ST_FAILED, Some(reason)).await.unwrap();
            up.push(t.id);
        }
        rt.media_network_back().await;
        until(async || status_of(&rt, &up[0]).await == "done").await;
        until(async || status_of(&rt, &up[1]).await == "done").await;
        assert_eq!(status_of(&rt, &up[2]).await, "failed", "left to the user");
        rt.shutdown().await;
    }

    /// An upload another identity left (its placeholder is not signed
    /// with the keys of this session) never goes on by itself.
    #[tokio::test]
    async fn an_upload_of_another_identity_is_not_taken_up() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let path = dir.path().join("a.bin");
        tokio::fs::write(&path, b"0123456789").await.unwrap();
        // Its sender is "aaa…", not this session.
        let ph = placeholder(&rt, 0).await;
        let id = upload(&rt, &path, &ph, transfers::ST_PAUSED).await;
        transfers::set_status(&rt.store, &id, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();
        // These two are what takes a transfer up by itself (the start of the
        // session ran the first before the row was made), and each starts
        // a job only for what it counts: nothing runs that could change the
        // row, now or later.
        assert_eq!(rt.resume_interrupted().await.unwrap(), 0);
        assert_eq!(rt.media_retry_failed(None).await.unwrap(), 0);
        assert_eq!(status_of(&rt, &id).await, "paused");
        rt.shutdown().await;
    }

    /// `MemFetch` that counts every request.
    struct Counted(MemoryBackend, Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl messenger_media::download::BlobFetcher for Counted {
        async fn fetch(&self, url: &str, max: u64) -> Result<Option<Vec<u8>>> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MemFetch(self.0.clone()).fetch(url, max).await
        }
    }

    /// Its files go to `backend` and come from there, every request counted.
    fn use_counted(rt: &mut MessengerRuntime, backend: &MemoryBackend) -> Arc<std::sync::atomic::AtomicUsize> {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        rt.dm().set_gate(false);
        rt.media = rt.media.clone().with_backend(Arc::new(backend.clone()), Arc::new(Counted(backend.clone(), calls.clone())));
        calls
    }

    /// A file of `bytes` uploaded to the backend of `rt`, and received in
    /// `chat` as `id` under `name` from the server of the project: what
    /// the automatic path fetches by itself.
    async fn received_file(rt: &MessengerRuntime, dir: &Path, id: &str, chat: &str, name: &str, bytes: &[u8]) -> MediaDescriptor {
        let keys = rt.identity().load_keys().await.unwrap();
        let (manifest, _) = rt.relays.current_manifest().await.unwrap();
        let project = manifest.media.first().expect("the manifest names a media server").url.clone();
        let theirs = dir.join(format!("{id}.src"));
        tokio::fs::write(&theirs, bytes).await.unwrap();
        let blob = rt.media.queue_upload(&theirs, "dm:x", "x").await.unwrap();
        let mut d = rt.media.run_upload(&blob.id, &keys, None, &UiSink(rt.ui.clone())).await.unwrap().unwrap();
        d.servers = vec![format!("{project}/b")];
        d.name = name.into();
        let m = NewMessage {
            id: id.into(),
            chat_id: chat.into(),
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 1,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(serde_json::to_string(&d).unwrap()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        d
    }

    /// Whether `events` holds the news that the message `id` changed.
    fn told_updated(events: &mut broadcast::Receiver<UiEvent>, id: &str) -> bool {
        let mut told = false;
        while let Ok(ev) = events.try_recv() {
            told |= ev.name == messenger_dm::UI_EVENT_DM_UPDATED && ev.payload["message_id"] == id;
        }
        told
    }

    /// The servers no longer hold a file: its message is marked gone, the
    /// bubble is told, and nothing asks for it by itself again (neither
    /// the automatic path nor "retry all"); its row is not listed. The
    /// user's own download asks again and, the file back, ends done and
    /// takes the mark away.
    #[tokio::test]
    async fn a_file_the_servers_lost_is_marked_and_asked_for_only_by_the_user() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        let calls = use_counted(&mut rt, &backend);
        crate::testing::log_in(&rt).await;
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        received_file(&rt, dir.path(), "in-1", &chat, "lost.bin", &[5u8; 2_000]).await;
        let kept = std::mem::take(&mut *backend.blobs.lock().unwrap());
        let mut events = rt.ui.subscribe();
        let gone = async || rt.dm.message("in-1").await.unwrap().unwrap().media.as_ref().is_some_and(messenger_dm::media::is_gone);

        let e = rt.media_download("in-1", false).await.unwrap_err();
        assert_eq!(short_reason(&e), REASON_GONE, "{e}");
        let asked = calls.load(std::sync::atomic::Ordering::SeqCst);
        assert!(asked > 0);
        assert!(gone().await, "the message says it");
        assert!(told_updated(&mut events, "in-1"), "the bubble hears it");
        let t = rt.media.transfer_for_message("in-1", DIR_DOWN).await.unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.failure_reason.as_deref()), ("gone", Some(REASON_GONE)));
        assert!(rt.media_transfers().await.unwrap().is_empty(), "not listed");

        assert_eq!(rt.media_download("in-1", false).await.unwrap(), None, "not by itself");
        assert_eq!(rt.media_retry_failed(None).await.unwrap(), 0);
        assert_eq!(rt.media_retry_failed(Some(chat.as_str())).await.unwrap(), 0);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), asked, "nothing more was asked");

        // The file is back; the user asks for it.
        *backend.blobs.lock().unwrap() = kept;
        assert!(rt.media_download("in-1", true).await.unwrap().is_some());
        assert!(!gone().await, "the mark went");
        assert!(told_updated(&mut events, "in-1"));
        assert_eq!(status_of(&rt, &t.id).await, "done");
        rt.shutdown().await;
    }

    /// The same bytes are in the cache under another name: a message
    /// marked gone gets them with no request, and loses the mark.
    #[tokio::test]
    async fn a_file_marked_gone_but_here_under_another_name_comes_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        let calls = use_counted(&mut rt, &backend);
        crate::testing::log_in(&rt).await;
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        let d = received_file(&rt, dir.path(), "in-1", &chat, "first.bin", &[6u8; 2_000]).await;
        let first = rt.media_download("in-1", false).await.unwrap().unwrap();
        let asked = calls.load(std::sync::atomic::Ordering::SeqCst);
        // The same file sent again under another name, and found gone
        // before (the servers dropped it meanwhile).
        let mut again = serde_json::to_value(&d).unwrap();
        again["name"] = "second.bin".into();
        let m = NewMessage {
            id: "in-2".into(),
            chat_id: chat.clone(),
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 2,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(again.to_string()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        assert!(rt.dm.media_set_gone("in-2", true).await.unwrap());
        backend.blobs.lock().unwrap().clear();
        let mut events = rt.ui.subscribe();

        let second = rt.media_download("in-2", false).await.unwrap().expect("from the cache");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), asked, "no request");
        assert_ne!(second, first);
        assert!(second.ends_with("second.bin"));
        assert_eq!(tokio::fs::read(&second).await.unwrap(), tokio::fs::read(&first).await.unwrap());
        let fields = rt.dm.message("in-2").await.unwrap().unwrap().media.unwrap();
        assert!(!messenger_dm::media::is_gone(&fields), "{fields}");
        assert!(told_updated(&mut events, "in-2"));
        rt.shutdown().await;
    }

    /// `MemFetch` that answers only once `open` says so, every request
    /// counted; `wrong` hands out bytes that are not the chunk asked for.
    struct Held {
        backend: MemoryBackend,
        open: tokio::sync::watch::Receiver<bool>,
        calls: Arc<std::sync::atomic::AtomicUsize>,
        wrong: bool,
    }

    #[async_trait::async_trait]
    impl messenger_media::download::BlobFetcher for Held {
        async fn fetch(&self, url: &str, max: u64) -> Result<Option<Vec<u8>>> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = self.open.clone().wait_for(|open| *open).await;
            match MemFetch(self.backend.clone()).fetch(url, max).await? {
                Some(mut bytes) if self.wrong => {
                    bytes[0] ^= 0xff;
                    Ok(Some(bytes))
                }
                other => Ok(other),
            }
        }
    }

    /// Its files go to `backend` and come from there once the sender says
    /// so (`true`); every request counted.
    fn use_held(
        rt: &mut MessengerRuntime,
        backend: &MemoryBackend,
        open: bool,
        wrong: bool,
    ) -> (tokio::sync::watch::Sender<bool>, Arc<std::sync::atomic::AtomicUsize>) {
        let (tx, rx) = tokio::sync::watch::channel(open);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let held = Held { backend: backend.clone(), open: rx, calls: calls.clone(), wrong };
        rt.dm().set_gate(false);
        rt.media = rt.media.clone().with_backend(Arc::new(backend.clone()), Arc::new(held));
        (tx, calls)
    }

    /// The task of a download `start_download` let go ends (thirty seconds
    /// at most, far beyond what a busy runner needs).
    async fn ended(task: tokio::task::JoinHandle<()>) {
        tokio::time::timeout(std::time::Duration::from_secs(30), task).await.expect("the task ended").expect("no panic");
    }

    /// A second start of a message whose task holds its entry gets none,
    /// and leaves the first's where it is; the entry goes with its holder.
    #[test]
    fn a_second_start_of_a_message_takes_no_entry_and_leaves_the_first() {
        let dir = Path::new("/nowhere/a-second-start");
        let first = Starting::take(dir, "m").expect("the first takes it");
        assert!(Starting::take(dir, "m").is_none(), "the second gets none");
        assert!(Starting::held(dir, "m"), "the first's entry stays");
        assert!(Starting::take(dir, "other").is_some(), "another message is its own");
        drop(first);
        assert!(!Starting::held(dir, "m"));
    }

    /// What a start answered, when it let no task go.
    fn no_task((start, task): (DownloadStart, Option<tokio::task::JoinHandle<()>>)) -> DownloadStart {
        assert!(task.is_none(), "no second transfer");
        start
    }

    /// On a slow link the page is answered while the file is still on its way, and follows it
    /// by its row. A second start meanwhile, even at the same moment,
    /// makes no second transfer; the file arrives after the answer, the
    /// row says done, and the next start finds it here.
    #[tokio::test]
    async fn the_page_is_answered_before_the_file_comes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        let (open, calls) = use_held(&mut rt, &backend, false, false);
        crate::testing::log_in(&rt).await;
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        received_file(&rt, dir.path(), "in-1", &chat, "held.bin", &[7u8; 2_000]).await;
        let mut events = rt.ui.subscribe();

        // Two at the same moment (a double tap): one task, one row.
        let (a, b) = tokio::join!(rt.start_download("in-1", false), rt.start_download("in-1", true));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!((&a.0, &b.0), (&DownloadStart::Started, &DownloadStart::Started));
        let mut tasks: Vec<_> = [a.1, b.1].into_iter().flatten().collect();
        assert_eq!(tasks.len(), 1, "one transfer");
        let task = tasks.pop().unwrap();

        // Answered, and the server has not handed anything out yet.
        until(async || calls.load(std::sync::atomic::Ordering::SeqCst) > 0).await;
        let t = rt.media.transfer_for_message("in-1", DIR_DOWN).await.unwrap().expect("its row");
        until(async || status_of(&rt, &t.id).await == "running").await;
        assert!(rt.media_local_path("in-1").await.unwrap().is_none(), "not here yet");
        // Once its run is registered, a start sees it.
        assert_eq!(no_task(rt.start_download("in-1", true).await.unwrap()), DownloadStart::Started);
        assert_eq!(no_task(rt.start_download("in-1", false).await.unwrap()), DownloadStart::Started);
        let rows = rt.media_transfers().await.unwrap().into_iter().filter(|x| x.message_id.as_deref() == Some("in-1")).count();
        assert_eq!(rows, 1);

        open.send(true).unwrap();
        ended(task).await;
        assert_eq!(status_of(&rt, &t.id).await, "done");
        let here = rt.media_local_path("in-1").await.unwrap().expect("the file came");
        assert_eq!(tokio::fs::read(&here).await.unwrap(), vec![7u8; 2_000]);
        assert!(progress_told(&mut events).contains(&(t.id.clone(), "done".to_string())), "the page hears the end");
        assert!(!Starting::held(rt.media.cache_dir(), "in-1"));
        assert_eq!(no_task(rt.start_download("in-1", false).await.unwrap()), DownloadStart::Here(here));
        rt.shutdown().await;
    }

    /// A manual start whose transfer fails is answered `Started`; the
    /// failure reaches the page by the row (failed, with its reason) and
    /// its event. A file the servers lost marks its message, as the waiting
    /// call did. What is decided on this device alone (an unknown message,
    /// a descriptor that does not hold) is refused by the call itself,
    /// and starts nothing.
    #[tokio::test]
    async fn a_failure_of_a_started_download_is_told_by_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        let (_open, _calls) = use_held(&mut rt, &backend, true, true);
        crate::testing::log_in(&rt).await;
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        let d = received_file(&rt, dir.path(), "in-1", &chat, "bad.bin", &[8u8; 2_000]).await;
        let mut events = rt.ui.subscribe();

        let (start, task) = rt.start_download("in-1", true).await.unwrap();
        assert_eq!(start, DownloadStart::Started);
        ended(task.expect("a task")).await;
        let t = rt.media.transfer_for_message("in-1", DIR_DOWN).await.unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.failure_reason.as_deref()), ("failed", Some("err.chunk_hash_mismatch")));
        assert!(progress_told(&mut events).contains(&(t.id.clone(), "failed".to_string())), "the page hears it");

        // Lost by the servers: the message is marked, the bubble told.
        received_file(&rt, dir.path(), "in-2", &chat, "lost.bin", &[9u8; 2_000]).await;
        backend.blobs.lock().unwrap().clear();
        let (start, task) = rt.start_download("in-2", true).await.unwrap();
        assert_eq!(start, DownloadStart::Started);
        ended(task.expect("a task")).await;
        let fields = rt.dm.message("in-2").await.unwrap().unwrap().media.unwrap();
        assert!(messenger_dm::media::is_gone(&fields), "{fields}");
        assert!(told_updated(&mut events, "in-2"));
        let t = rt.media.transfer_for_message("in-2", DIR_DOWN).await.unwrap().unwrap();
        assert_eq!(t.status, "gone");

        // Refused at once, nothing started.
        assert!(rt.start_download("nope", true).await.is_err());
        let mut broken = serde_json::to_value(&d).unwrap();
        broken["chunks"] = serde_json::json!([]);
        let m = NewMessage {
            id: "in-3".into(),
            chat_id: chat.clone(),
            wire_id: None,
            direction: messages::DIR_IN.into(),
            status: messages::STATUS_RECEIVED.into(),
            content_type: messages::CT_MEDIA.into(),
            text: None,
            envelope_json: "{}".into(),
            sender_pubkey: "b".repeat(64),
            reply_to_id: None,
            target_id: None,
            created_at: 3,
            is_hidden: false,
            outbox_local_id: None,
            media_json: Some(broken.to_string()),
        };
        messages::insert(&rt.store, &m).await.unwrap();
        assert!(rt.start_download("in-3", true).await.is_err());
        assert!(rt.media.transfer_for_message("in-3", DIR_DOWN).await.unwrap().is_none());
        rt.shutdown().await;
    }

    /// The end of the runtime (a lock, a switch of the account, the app
    /// closed: `MessengerState::stop`) ends a download the page started
    /// while its server still holds the file back: its task returns, and
    /// the row is left paused by the end, as a restart leaves it, for the
    /// next session to take up.
    #[tokio::test]
    async fn the_end_of_the_runtime_ends_a_download_the_page_started() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let mut rt = runtime(&cfg, &secrets).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        let (_open, calls) = use_held(&mut rt, &backend, false, false);
        crate::testing::log_in(&rt).await;
        let chat = messenger_store::chats::ensure_dm(&rt.store, &"b".repeat(64), None).await.unwrap().id;
        received_file(&rt, dir.path(), "in-1", &chat, "held.bin", &[7u8; 2_000]).await;

        let (start, task) = rt.start_download("in-1", true).await.unwrap();
        assert_eq!(start, DownloadStart::Started);
        until(async || calls.load(std::sync::atomic::Ordering::SeqCst) > 0).await;
        let t = rt.media.transfer_for_message("in-1", DIR_DOWN).await.unwrap().unwrap();
        until(async || status_of(&rt, &t.id).await == "running").await;

        let cache = rt.media.cache_dir().to_path_buf();
        rt.shutdown().await;
        ended(task.expect("a task")).await;
        assert!(!Starting::held(&cache, "in-1"));
        drop(rt);

        // Started again without taking it up (that would go to the network):
        // the row as the end left it, or as the start finds one left under way.
        let next = runtime(&cfg.clone().without_resume(), &secrets).await;
        let row = next.media.transfer(&t.id).await.unwrap().unwrap();
        assert_eq!((row.status.as_str(), row.failure_reason.as_deref()), ("paused", Some(REASON_INTERRUPTED)));
        next.shutdown().await;
    }

    /// "Retry all" in the panel of one chat starts the downloads of that
    /// chat only; without a chat, those of every chat.
    #[tokio::test]
    async fn retry_all_of_one_chat_leaves_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        crate::testing::log_in(&rt).await;
        let mut failed = Vec::new();
        for (n, peer) in ["b", "c"].into_iter().enumerate() {
            let chat = messenger_store::chats::ensure_dm(&rt.store, &peer.repeat(64), None).await.unwrap().id;
            let id = format!("in-{n}");
            let d = received_file(&rt, dir.path(), &id, &chat, "f.bin", &[n as u8; 2_000]).await;
            let row = transfers::TransferRow {
                id: format!("down-{n}"),
                direction: DIR_DOWN.into(),
                message_id: Some(id),
                chat_id: Some(chat.clone()),
                local_path: None,
                file_name: d.name.clone(),
                mime: d.mime.clone(),
                size: d.size as i64,
                sha256: Some(d.sha256.clone()),
                status: transfers::ST_FAILED.into(),
                done_bytes: 0,
                attempts: 3,
                failure_reason: Some("err.network".into()),
                state_json: "{}".into(),
                created_at: 0,
                updated_at: 0,
            };
            transfers::insert_transfer(&rt.store, &row).await.unwrap();
            failed.push((chat, row.id));
        }

        assert_eq!(rt.media_retry_failed(Some(failed[0].0.as_str())).await.unwrap(), 1);
        until(async || status_of(&rt, &failed[0].1).await == "done").await;
        assert_eq!(status_of(&rt, &failed[1].1).await, "failed", "another chat");
        assert_eq!(rt.media_retry_failed(None).await.unwrap(), 1);
        until(async || status_of(&rt, &failed[1].1).await == "done").await;
        rt.shutdown().await;
    }

    /// A pause and a resume while a photo waits to be made smaller leave
    /// it to the job that waits: it is made smaller once, and the row and
    /// the message name the same file.
    #[tokio::test]
    async fn a_photo_paused_and_resumed_while_it_waits_is_made_smaller_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let big = dir.path().join("album.png");
        picture(1600, 1200).save(&big).unwrap();

        let taken = rt.photo_slots.clone().acquire_many_owned(PHOTO_SLOTS as u32).await.unwrap();
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || rt.media.transfer(&t).await.unwrap().unwrap().stage == TransferStage::Preparing).await;
        for _ in 0..2 {
            rt.media_pause(&t).await.unwrap();
            assert_eq!(status_of(&rt, &t).await, "paused");
            rt.media_resume(&t).await.unwrap();
            until(async || status_of(&rt, &t).await == "queued").await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        drop(taken);
        until(async || status_of(&rt, &t).await == "done").await;
        let row = rt.media.transfer(&t).await.unwrap().unwrap();
        let m = sent(&rt, &t).await;
        assert_eq!(m["local_path"].as_str(), row.local_path.as_deref());
        let made = std::fs::read_dir(cfg.data_dir().join("outgoing")).unwrap().count();
        assert_eq!(made, 1, "made smaller once");
        rt.shutdown().await;
    }

    /// The app ended after the row of an upload took the photo made
    /// smaller and before its placeholder did: the next run tells the
    /// placeholder first, so the message says a JPEG of its real size.
    #[tokio::test]
    async fn a_placeholder_behind_its_row_follows_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let keys = rt.session_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let big = dir.path().join("holiday.png");
        picture(1600, 1200).save(&big).unwrap();
        let jpeg = cfg.data_dir().join("outgoing").join("5e").join("holiday.jpg");
        std::fs::create_dir_all(jpeg.parent().unwrap()).unwrap();
        picture(640, 480).save(&jpeg).unwrap();

        let fields = serde_json::json!({
            "name": "holiday.png", "mime": "image/png", "kind": "image", "dim": [1600, 1200],
            "size": std::fs::metadata(&big).unwrap().len(), "local_path": big.to_string_lossy(),
        });
        let ph = rt.dm.media_placeholder(&keys, &peer, fields, None, messenger_core::TextFormat::Plain).await.unwrap();
        let t = rt.media.queue_upload(&big, &ph.chat_id, &ph.id).await.unwrap().id;
        assert!(rt.media.replace_file(&t, &jpeg).await.unwrap().is_some());
        transfers::set_status(&rt.store, &t, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();

        assert_eq!(rt.resume_interrupted().await.unwrap(), 1);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["mime"].as_str()), (Some("holiday.jpg"), Some("image/jpeg")));
        assert_eq!(m["dim"], serde_json::json!([640, 480]));
        assert_eq!(m["size"].as_u64(), Some(std::fs::metadata(&jpeg).unwrap().len()));
        assert!(big.exists(), "the picked file stays");
        rt.shutdown().await;
    }

    /// A photo planned as it was picked and sent once it is made: the
    /// message is born with the photo made (its name, type, size and
    /// picture), never shows the size of the source nor a preparing stage,
    /// and what goes is that very file, byte for byte; the app's copy of
    /// the source goes at once.
    #[tokio::test]
    async fn a_photo_planned_ahead_is_sent_as_it_was_made() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        // The copy a phone's pick makes.
        let copy = outgoing.join("1a").join("holiday.png");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        picture(1600, 1200).save(&copy).unwrap();
        let size = std::fs::metadata(&copy).unwrap().len();
        let (jpeg, _) = messenger_media::prepare::smaller_photo(&copy, PhotoQuality::Sd).unwrap();

        let plan = rt.photo_plan(&copy, PhotoQuality::Sd).await;
        assert_eq!(plan, PhotoPlan { as_is: false, size, expected: jpeg.len() as u64, dim: Some((PHOTO_SIDE, 960)) });
        assert_eq!(rt.photo_plan(&copy, PhotoQuality::Sd).await, plan, "asked again: the same file");
        assert_eq!(rt.photo_plan(&copy, PhotoQuality::Full).await, PhotoPlan { as_is: true, size, expected: size, dim: Some((1600, 1200)) });

        let mut events = rt.ui_events();
        let ph = rt.dm_send_file(&peer, &copy, Some("sea"), None, PhotoQuality::Sd).await.unwrap();
        let fields = ph.media.clone().unwrap();
        assert_eq!((fields["name"].as_str(), fields["mime"].as_str()), (Some("holiday.jpg"), Some("image/jpeg")));
        assert_eq!((fields["size"].as_u64(), fields["dim"].clone()), (Some(plan.expected), serde_json::json!([PHOTO_SIDE, 960])));
        let local = PathBuf::from(fields["local_path"].as_str().unwrap());
        assert_eq!(std::fs::read(&local).unwrap(), jpeg, "the photo made ahead");
        assert!(!copy.exists() && !copy.parent().unwrap().exists(), "the copy of the source went");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("holiday.jpg"), Some(plan.expected)));
        assert_eq!(m["local_path"].as_str(), Some(local.to_string_lossy().as_ref()), "not made again");
        assert_eq!(std::fs::read(&local).unwrap(), jpeg);
        assert!(m["thumb"].as_str().is_some_and(valid_thumb));
        let told = told_of(&mut events, &t);
        assert!(told.iter().all(|p| p.stage != TransferStage::Preparing && p.total_bytes == plan.expected), "{told:?}");
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1, "made once");
        rt.shutdown().await;
    }

    /// A photo sent while it is still being made goes at once as its
    /// source, and its upload takes the photo when it is made, in the
    /// preparing stage, through a pause and a resume: one photo made.
    #[tokio::test]
    async fn a_photo_sent_while_it_is_being_made_takes_it_when_made() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        let big = dir.path().join("album.png");
        picture(1600, 1200).save(&big).unwrap();
        let size = std::fs::metadata(&big).unwrap().len();

        // Every slot is taken: the photo waits to be made.
        let taken = rt.photo_slots.clone().acquire_many_owned(PHOTO_SLOTS as u32).await.unwrap();
        let plan = tokio::spawn({
            let (big, out, slots) = (big.clone(), MadeIn::Folders(outgoing.clone()), rt.photo_slots.clone());
            async move { Ahead::shared().plan(&big, PhotoQuality::Sd, &out, &slots).await }
        });
        until(async || Ahead::shared().planned(&big)).await;
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap();
        let fields = ph.media.clone().unwrap();
        assert_eq!((fields["name"].as_str(), fields["size"].as_u64()), (Some("album.png"), Some(size)), "sent at once, as its source");
        let t = transfer_of(&ph);
        until(async || rt.media.transfer(&t).await.unwrap().unwrap().stage == TransferStage::Preparing).await;
        rt.media_pause(&t).await.unwrap();
        assert_eq!(status_of(&rt, &t).await, "paused");
        rt.media_resume(&t).await.unwrap();
        until(async || status_of(&rt, &t).await == "queued").await;
        drop(taken);
        until(async || status_of(&rt, &t).await == "done").await;
        let plan = plan.await.unwrap();
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64(), m["dim"].clone()), (Some("album.jpg"), plan.expected.into(), serde_json::json!([PHOTO_SIDE, 960])));
        let local = PathBuf::from(m["local_path"].as_str().unwrap());
        assert_eq!(std::fs::read(&local).unwrap(), messenger_media::prepare::smaller_photo(&big, PhotoQuality::Sd).unwrap().0);
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1, "made once");
        assert!(big.exists(), "the picked file stays");
        rt.shutdown().await;
    }

    /// A photo planned in SD and sent in HD is made in HD, and the SD
    /// photo goes; one planned in SD and sent as it is goes as its source,
    /// and the SD photo goes too.
    #[tokio::test]
    async fn a_photo_sent_at_another_level_than_planned_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        let huge = dir.path().join("panorama.png");
        picture(2800, 2100).save(&huge).unwrap();
        let huge_len = std::fs::metadata(&huge).unwrap().len();

        assert!(!rt.photo_plan(&huge, PhotoQuality::Sd).await.as_is);
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1);
        let ph = rt.dm_send_file(&peer, &huge, None, None, PhotoQuality::Hd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["dim"].clone()), (Some("panorama.jpg"), serde_json::json!([PHOTO_HD_SIDE, 1920])));
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1, "only the HD photo, which went");
        assert!(!Ahead::shared().planned(&huge));

        assert!(!rt.photo_plan(&huge, PhotoQuality::Sd).await.as_is);
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 2);
        let ph = rt.dm_send_file(&peer, &huge, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("panorama.png"), Some(huge_len)));
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1, "the SD photo went");
        assert!(!Ahead::shared().planned(&huge));
        rt.shutdown().await;
    }

    /// A photo forgotten while its sending waits for it in the preparing
    /// stage: the question about it is told nothing, and the sending makes
    /// the photo itself, once.
    #[tokio::test]
    async fn a_photo_forgotten_while_its_sending_waits_is_made_by_the_sending() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        let big = dir.path().join("album.png");
        picture(1600, 1200).save(&big).unwrap();

        let taken = rt.photo_slots.clone().acquire_many_owned(PHOTO_SLOTS as u32).await.unwrap();
        let plan = tokio::spawn({
            let (big, out, slots) = (big.clone(), MadeIn::Folders(outgoing.clone()), rt.photo_slots.clone());
            async move { Ahead::shared().plan(&big, PhotoQuality::Sd, &out, &slots).await }
        });
        until(async || Ahead::shared().planned(&big)).await;
        let ph = rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || rt.media.transfer(&t).await.unwrap().unwrap().stage == TransferStage::Preparing).await;
        rt.photo_forget(&big).await;
        assert_eq!(plan.await.unwrap(), PhotoPlan::unread(), "dropped: nothing to say");
        drop(taken);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["dim"].clone()), (Some("album.jpg"), serde_json::json!([PHOTO_SIDE, 960])));
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 1, "made once, by the sending");
        rt.shutdown().await;
    }

    /// An album of photos planned ahead and sent together: each message is
    /// born with its own photo made, in the order picked, and nothing is
    /// made twice.
    #[tokio::test]
    async fn an_album_planned_ahead_goes_as_it_was_made() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        let photos: Vec<PathBuf> = (0..3u32)
            .map(|i| {
                let p = dir.path().join(format!("trip{i}.png"));
                picture(1600 + 200 * i, 1200).save(&p).unwrap();
                p
            })
            .collect();
        let mut plans = Vec::new();
        for p in &photos {
            plans.push(rt.photo_plan(p, PhotoQuality::Sd).await);
        }
        let mut sent_ids = Vec::new();
        for (i, p) in photos.iter().enumerate() {
            let ph = rt.dm_send_file_with(&peer, p, None, TextFormat::Plain, Some(("b1234567", Some(i as u32))), PhotoQuality::Sd, None).await.unwrap();
            let f = ph.media.clone().unwrap();
            assert_eq!((f["name"].as_str(), f["size"].as_u64(), f["dim"].clone()), (Some(format!("trip{i}.jpg").as_str()), Some(plans[i].expected), serde_json::json!(plans[i].dim)), "{i}");
            assert_eq!(f["pos"].as_u64(), Some(i as u64));
            sent_ids.push(transfer_of(&ph));
        }
        for (i, t) in sent_ids.iter().enumerate() {
            until(async || status_of(&rt, t).await == "done").await;
            let m = sent(&rt, t).await;
            assert_eq!((m["batch"].as_str(), m["pos"].as_u64(), m["size"].as_u64()), (Some("b1234567"), Some(i as u64), Some(plans[i].expected)));
        }
        assert_eq!(std::fs::read_dir(&outgoing).unwrap().count(), 3, "one photo made each");
        rt.shutdown().await;
    }

    /// A path nothing can be read of is planned as nothing read; a file
    /// that is no picture goes as it is.
    #[tokio::test]
    async fn the_plan_of_what_is_no_photo_is_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        assert_eq!(rt.photo_plan(&dir.path().join("none.jpg"), PhotoQuality::Sd).await, PhotoPlan::unread());
        let notes = dir.path().join("notes.txt");
        std::fs::write(&notes, b"hello").unwrap();
        assert_eq!(rt.photo_plan(&notes, PhotoQuality::Hd).await, PhotoPlan { as_is: true, size: 5, expected: 5, dim: None });
        rt.shutdown().await;
    }

    use crate::video::fake::{Answer, FakeTranscoder};
    use messenger_media::video::{AudioCodec, AudioInfo, Container, VideoCodec};
    use std::sync::atomic::Ordering;

    /// A phone's video: HEVC of 4K at 40 Mbit/s, a minute, with sound.
    fn phone_video() -> VideoInfo {
        VideoInfo {
            container: Container::Mov,
            video: VideoCodec::Hevc,
            width: 3840,
            height: 2160,
            rotation: 0,
            fps: 30.0,
            video_bps: 40_000_000,
            hdr: false,
            audio: Some(AudioInfo { codec: AudioCodec::Aac, bps: 128_000, channels: 2, sample_rate: 48_000 }),
            duration_ms: 60_000,
        }
    }

    /// A video every app plays, already about as small as SD asks.
    fn common_video() -> VideoInfo {
        VideoInfo { container: Container::Mp4, video: VideoCodec::H264, width: 640, height: 360, video_bps: 800_000, duration_ms: 30_000, ..phone_video() }
    }

    /// `fake` is the platform's transcoder of `rt`, with slots of its own:
    /// the tests of the process run at once.
    fn use_transcoder(rt: &mut MessengerRuntime, fake: &Arc<FakeTranscoder>) {
        rt.videos.slots = Arc::new(Semaphore::new(video::VIDEO_SLOTS));
        rt.set_video_transcoder(Some(fake.clone()));
    }

    /// A file of `len` bytes at `path`, its folder made.
    fn file_at(path: &Path, len: usize) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![1u8; len]).unwrap();
        path.to_path_buf()
    }

    /// The unfinished files of transcodes left anywhere in `dir`.
    fn parts(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(parts(&path));
            } else if path.to_string_lossy().ends_with(".part") {
                out.push(path);
            }
        }
        out
    }

    /// The events told so far of `transfer`.
    fn told_of(events: &mut broadcast::Receiver<UiEvent>, transfer: &str) -> Vec<Progress> {
        let mut told = Vec::new();
        while let Ok(ev) = events.try_recv() {
            if ev.name == UI_EVENT_TRANSFER && ev.payload["transfer_id"] == transfer {
                told.push(serde_json::from_value(ev.payload).unwrap());
            }
        }
        told
    }

    /// What went on the wire of the message that took the place of the
    /// placeholder of `transfer`.
    async fn wire_of(rt: &MessengerRuntime, transfer: &str) -> String {
        let id = rt.media.transfer(transfer).await.unwrap().unwrap().message_id.unwrap();
        messages::get(rt.store(), &id).await.unwrap().unwrap().envelope_json
    }

    async fn prepared_by_nobody(rt: &MessengerRuntime, transfer: &str) -> bool {
        !rt.preparing.lock().await.contains(transfer)
    }

    /// A phone's video sent in SD is written anew before its upload (the
    /// preparing stage, its progress told and never going back): the row,
    /// the placeholder and the message name the new MP4, with its size,
    /// picture and length (the platform's, not the length the page knew);
    /// the copy the app made of the source goes, and nothing unfinished is
    /// left. In HD the same at HD's bounds. The level is never on the wire.
    #[tokio::test]
    async fn a_video_is_written_anew_at_its_level() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        // As `messenger_media_import` copies a phone's pick.
        let copy = file_at(&outgoing.join("7a").join("IMG_0001.MOV"), 50_000);
        let poster = Poster { jpeg: String::new(), width: 3840, height: 2160, duration_ms: Some(59_000) };

        let mut events = rt.ui_events();
        let ph = rt.dm_send_file_with(&peer, &copy, None, TextFormat::Plain, None, PhotoQuality::Sd, Some(poster)).await.unwrap();
        assert_eq!(ph.media.as_ref().unwrap()["duration_ms"].as_u64(), Some(59_000), "the page's length until the platform tells it");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["mime"].as_str()), (Some("IMG_0001.mp4"), Some("video/mp4")));
        assert_eq!(m["size"].as_u64(), Some(2_000));
        assert_eq!(m["dim"], serde_json::json!([854, 480]));
        assert_eq!(m["duration_ms"].as_u64(), Some(60_007), "the length the transcoder wrote");
        assert!(m.get("quality").is_none() && m.get(FIELD_UNCOMPRESSED).is_none(), "{m}");
        let local = PathBuf::from(m["local_path"].as_str().unwrap());
        assert!(local.starts_with(&outgoing) && local.extension().is_some_and(|e| e == "mp4"), "{local:?}");
        assert_eq!(std::fs::metadata(&local).unwrap().len(), 2_000);
        assert_eq!(rt.media.transfer(&t).await.unwrap().unwrap().local_path.as_deref(), Some(local.to_string_lossy().as_ref()));
        assert!(!copy.parent().unwrap().exists(), "the copy of the source went");
        assert!(parts(&outgoing).is_empty());
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (1, 1));
        assert_eq!(fake.asked.lock().unwrap()[0].1, video::SD);

        let told = told_of(&mut events, &t);
        assert_eq!(told.first().map(|p| p.stage), Some(TransferStage::Preparing), "{told:?}");
        let prepared: Vec<u16> = told.iter().filter(|p| p.stage == TransferStage::Preparing).filter_map(|p| p.prepared).collect();
        assert!(prepared.windows(2).all(|w| w[0] <= w[1]), "never goes back: {prepared:?}");
        assert_eq!(prepared.last(), Some(&1000), "the last word is told: {prepared:?}");
        assert!(told.iter().filter(|p| p.stage != TransferStage::Preparing).all(|p| p.prepared.is_none()));
        assert_eq!(told.last().unwrap().status, "done");

        // HD: at HD's bounds; the level kept with the upload, never on the wire.
        let film = file_at(&dir.path().join("film.mov"), 50_000);
        let ph = rt.dm_send_file(&peer, &film, None, None, PhotoQuality::Hd).await.unwrap();
        assert_eq!(ph.media.as_ref().unwrap()["quality"], "hd");
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["dim"].clone()), (Some("film.mp4"), serde_json::json!([1280, 720])));
        assert_eq!(fake.asked.lock().unwrap()[1].1, video::HD);
        assert!(m.get("quality").is_none(), "{m}");
        let wire = wire_of(&rt, &t).await;
        assert!(!wire.contains("quality") && !wire.contains(FIELD_UNCOMPRESSED) && !wire.contains("local_path"), "{wire}");
        assert!(film.exists(), "the user's own file stays");
        rt.shutdown().await;
    }

    /// A video the level asks nothing of goes as it is, its picture and
    /// length read by the platform; in Full nothing is even read; without a
    /// transcoder every video goes as it did before the levels.
    #[tokio::test]
    async fn a_video_its_level_asks_nothing_of_goes_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(common_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let clip = file_at(&dir.path().join("clip.mp4"), 50_000);

        // The page knew a length; the platform's is the one that goes.
        let poster = Poster { jpeg: String::new(), width: 0, height: 0, duration_ms: Some(29_000) };
        let ph = rt.dm_send_file_with(&peer, &clip, None, TextFormat::Plain, None, PhotoQuality::Sd, Some(poster)).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("clip.mp4"), Some(50_000)));
        assert_eq!((m["dim"].clone(), m["duration_ms"].as_u64()), (serde_json::json!([640, 360]), Some(30_000)), "read by the platform");
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (1, 0));

        // Full: never written anew, however large; read only for what the
        // page did not say (`a_video_sent_as_it_is_says_its_picture_and_length`).
        *fake.info.lock().unwrap() = phone_video();
        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        assert_eq!(sent(&rt, &t).await["size"].as_u64(), Some(50_000));
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (2, 0));

        // No transcoder: as it is.
        rt.set_video_transcoder(None);
        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("clip.mp4"), Some(50_000)));
        assert!(m.get("dim").is_none(), "nothing read: {m}");
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (2, 0));
        rt.shutdown().await;
    }

    /// A video sent as it is (Full) where the platform reads videos: the
    /// message says its picture and its length as the platform reads them
    /// when the page gave no frame, never written anew and with no
    /// preparing stage; the size of a frame the page gave stays, the
    /// platform's length goes over the page's (as for any video read); a
    /// placeholder that says both is not read; a probe that fails changes
    /// nothing, and the file goes.
    #[tokio::test]
    async fn a_video_sent_as_it_is_says_its_picture_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let probes = || fake.probes.load(Ordering::SeqCst);

        // No frame from the page.
        let clip = file_at(&dir.path().join("IMG_0001.MOV"), 50_000);
        let mut events = rt.ui_events();
        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("IMG_0001.MOV"), Some(50_000)), "as it is");
        assert_eq!((m["dim"].clone(), m["duration_ms"].as_u64()), (serde_json::json!([3840, 2160]), Some(60_000)), "read by the platform");
        assert!(told_of(&mut events, &t).iter().all(|p| p.stage != TransferStage::Preparing && p.prepared.is_none()));
        assert_eq!((probes(), fake.calls.load(Ordering::SeqCst)), (1, 0));

        // A frame of its own size, no length: the size stays, the length is read.
        let other = file_at(&dir.path().join("IMG_0002.MOV"), 50_000);
        let poster = Poster { jpeg: String::new(), width: 1920, height: 1080, duration_ms: None };
        let ph = rt.dm_send_file_with(&peer, &other, None, TextFormat::Plain, None, PhotoQuality::Full, Some(poster)).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["dim"].clone(), m["duration_ms"].as_u64()), (serde_json::json!([1920, 1080]), Some(60_000)));
        assert_eq!(probes(), 2);

        // Both said: not read.
        let third = file_at(&dir.path().join("IMG_0003.MOV"), 50_000);
        let poster = Poster { jpeg: String::new(), width: 1280, height: 720, duration_ms: Some(12_000) };
        let ph = rt.dm_send_file_with(&peer, &third, None, TextFormat::Plain, None, PhotoQuality::Full, Some(poster)).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["dim"].clone(), m["duration_ms"].as_u64()), (serde_json::json!([1280, 720]), Some(12_000)));
        assert_eq!(probes(), 2);

        // The platform cannot read it: nothing said, the file goes.
        fake.probe_fails.store(true, Ordering::SeqCst);
        let odd = file_at(&dir.path().join("odd.mov"), 50_000);
        let ph = rt.dm_send_file(&peer, &odd, None, None, PhotoQuality::Full).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!(m["size"].as_u64(), Some(50_000));
        assert!(m.get("dim").is_none_or(|d| d.is_null()) && m.get("duration_ms").is_none_or(|d| d.is_null()), "{m}");
        assert_eq!((probes(), fake.calls.load(Ordering::SeqCst)), (3, 0));
        rt.shutdown().await;
    }

    /// A pause while a video is written anew stops the transcode at once
    /// and leaves nothing of it; the resume writes it from the start and
    /// the upload ends. A cancel stops it the same way and leaves nothing
    /// at all: no unfinished file, no copy of the source, no placeholder.
    #[tokio::test]
    async fn a_pause_or_a_cancel_stops_a_video_being_written_anew() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let outgoing = cfg.data_dir().join("outgoing");
        let copy = file_at(&outgoing.join("8b").join("trip.mov"), 50_000);

        let gate = fake.hold();
        let ph = rt.dm_send_file(&peer, &copy, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || fake.running.load(Ordering::SeqCst) == 1).await;
        assert_eq!(parts(&outgoing).len(), 1, "half written");
        rt.media_pause(&t).await.unwrap();
        until(async || fake.cancelled.load(Ordering::SeqCst) == 1).await;
        until(async || prepared_by_nobody(&rt, &t).await).await;
        assert_eq!(status_of(&rt, &t).await, "paused");
        assert!(parts(&outgoing).is_empty(), "nothing of it is left");
        assert!(copy.exists(), "the source waits for the resume");

        gate.add_permits(100);
        rt.media_resume(&t).await.unwrap();
        until(async || status_of(&rt, &t).await == "done").await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 2, "written from the start");
        assert_eq!(sent(&rt, &t).await["name"].as_str(), Some("trip.mp4"));
        assert!(parts(&outgoing).is_empty());

        // A cancel.
        fake.hold();
        let copy = file_at(&outgoing.join("9c").join("again.mov"), 50_000);
        let ph = rt.dm_send_file(&peer, &copy, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || fake.running.load(Ordering::SeqCst) == 1).await;
        rt.media_cancel(&t).await.unwrap();
        until(async || fake.cancelled.load(Ordering::SeqCst) == 2).await;
        until(async || prepared_by_nobody(&rt, &t).await).await;
        assert_eq!(status_of(&rt, &t).await, "cancelled");
        assert!(parts(&outgoing).is_empty());
        assert!(!copy.parent().unwrap().exists(), "the copy of the source went with it");
        assert!(rt.dm.message(&ph.id).await.unwrap().is_none(), "the placeholder went");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        rt.shutdown().await;
    }

    /// A video the platform could not write anew goes as it is: its
    /// placeholder says so (`FIELD_UNCOMPRESSED`), the message does not.
    #[tokio::test]
    async fn a_video_the_platform_could_not_write_goes_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        fake.script.lock().unwrap().push_back(Answer::Fail);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let clip = file_at(&dir.path().join("clip.mov"), 50_000);
        // The upload waits, so that the placeholder is seen.
        let gate = Arc::new(Semaphore::new(0));
        *backend.put_gate.lock().unwrap() = Some(gate.clone());

        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || rt.dm.message(&ph.id).await.unwrap().and_then(|m| m.media).is_some_and(|f| f[FIELD_UNCOMPRESSED] == true)).await;
        gate.add_permits(1000);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("clip.mov"), Some(50_000)));
        // What the platform read of the file goes with it: the picture as it is shown and the length.
        let read = phone_video();
        let (w, h) = read.upright();
        assert_eq!(m["dim"], serde_json::json!([w, h]), "{m}");
        assert_eq!(m["duration_ms"].as_u64(), Some(read.duration_ms), "{m}");
        assert!(m.get(FIELD_UNCOMPRESSED).is_none(), "{m}");
        assert!(!wire_of(&rt, &t).await.contains(FIELD_UNCOMPRESSED));
        assert!(parts(&cfg.data_dir().join("outgoing")).is_empty());
        rt.shutdown().await;
    }

    /// A video written anew that is no smaller than its source: the source
    /// goes, and nothing of the new one is left.
    #[tokio::test]
    async fn a_video_no_smaller_written_anew_goes_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 60_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let clip = file_at(&dir.path().join("small.mov"), 50_000);

        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("small.mov"), Some(50_000)));
        assert_eq!(m["dim"], serde_json::json!([3840, 2160]), "as the platform read the source");
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
        let outgoing = cfg.data_dir().join("outgoing");
        assert!(parts(&outgoing).is_empty());
        assert_eq!(std::fs::read_dir(&outgoing).map(|d| d.count()).unwrap_or(0), 0, "no folder of it either");
        rt.shutdown().await;
    }

    /// One video is written anew at a time: the next waits in the
    /// preparing stage, and a photo sent meanwhile does not wait for it.
    #[tokio::test]
    async fn videos_are_written_anew_one_at_a_time_and_photos_do_not_wait() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let gate = fake.hold();
        let mut ts = Vec::new();
        for name in ["one.mov", "two.mov"] {
            let clip = file_at(&dir.path().join(name), 50_000);
            ts.push(transfer_of(&rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Sd).await.unwrap()));
        }
        until(async || fake.running.load(Ordering::SeqCst) == 1).await;
        for t in &ts {
            until(async || rt.media.transfer(t).await.unwrap().unwrap().stage == TransferStage::Preparing).await;
        }
        let big = dir.path().join("photo.png");
        picture(1600, 1200).save(&big).unwrap();
        let photo = transfer_of(&rt.dm_send_file(&peer, &big, None, None, PhotoQuality::Sd).await.unwrap());
        until(async || status_of(&rt, &photo).await == "done").await;
        assert_eq!(fake.calls.load(Ordering::SeqCst), 1, "the second video waits for the first");

        gate.add_permits(100);
        for t in &ts {
            until(async || status_of(&rt, t).await == "done").await;
        }
        assert_eq!((fake.calls.load(Ordering::SeqCst), fake.most_at_once.load(Ordering::SeqCst)), (2, 1));
        rt.shutdown().await;
    }

    /// A transcode the system interrupted (an iPhone that took the time
    /// away) is written again from the start, by itself, and the file
    /// written anew goes, not the source.
    #[tokio::test]
    async fn a_video_whose_transcode_was_interrupted_is_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        fake.script.lock().unwrap().push_back(Answer::Interrupt);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();
        let clip = file_at(&dir.path().join("long.mov"), 50_000);

        let ph = rt.dm_send_file(&peer, &clip, None, None, PhotoQuality::Sd).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["size"].as_u64()), (Some("long.mp4"), Some(2_000)));
        assert!(m.get(FIELD_UNCOMPRESSED).is_none());
        assert_eq!(fake.calls.load(Ordering::SeqCst), 2);
        assert!(parts(&cfg.data_dir().join("outgoing")).is_empty());
        rt.shutdown().await;
    }

    /// A video circle is a recording: never read nor written anew.
    #[tokio::test]
    async fn a_circle_is_never_written_anew() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        let fake = FakeTranscoder::new(phone_video(), 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let peer = Keys::generate().public_key().to_hex();

        let rec = Recording { kind: MediaKind::Circle, mime: "video/mp4".into(), duration_ms: Some(4_000), waveform: None, bytes: vec![3u8; 40_000] };
        let ph = rt.dm_send_recording(&peer, rec, None).await.unwrap();
        let t = transfer_of(&ph);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["kind"].as_str(), m["size"].as_u64(), m["duration_ms"].as_u64()), (Some("circle"), Some(40_000), Some(4_000)));
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (0, 0));
        rt.shutdown().await;
    }

    /// The placeholder of a video picked, as `dm_send_file_with` makes it,
    /// and its upload queued, both left as the end of a run leaves them.
    async fn video_left_by_the_last_run(rt: &MessengerRuntime, source: &Path) -> (String, String) {
        let keys = rt.session_keys().await.unwrap();
        let peer = PubKey::parse(&Keys::generate().public_key().to_hex()).unwrap();
        let fields = serde_json::json!({
            "name": source.file_name().unwrap().to_string_lossy(), "mime": "video/quicktime", "kind": "video",
            "dim": [3840, 2160], "duration_ms": 59_000,
            "size": std::fs::metadata(source).unwrap().len(), "local_path": source.to_string_lossy(),
        });
        let ph = rt.dm.media_placeholder(&keys, &peer, fields, None, TextFormat::Plain).await.unwrap();
        let t = rt.media.queue_upload(source, &ph.chat_id, &ph.id).await.unwrap().id;
        (t, ph.id)
    }

    /// A video upload the end of the last run left queued is taken up as
    /// the next run's session starts, and the transcoder the host gives at
    /// the start writes it anew first: the source never goes.
    #[tokio::test]
    async fn a_video_left_by_the_last_run_is_written_anew_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let secrets = Arc::new(MemorySecretStore::unlocked());
        let rt = runtime(&cfg, &secrets).await;
        rt.dm().set_gate(false);
        with_session(&rt).await;
        let outgoing = cfg.data_dir().join("outgoing");
        let copy = file_at(&outgoing.join("7a").join("IMG_0002.MOV"), 50_000);
        let (t, placeholder) = video_left_by_the_last_run(&rt, &copy).await;
        transfers::set_status(&rt.store, &t, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();
        rt.shutdown().await;

        let fake = FakeTranscoder::new(phone_video(), 2_000);
        let rt = MessengerRuntime::start_with_transcoder(cfg.clone(), secrets.clone(), Some(fake.clone())).await.unwrap();
        // Nothing was set after the start: the session took the upload up
        // with the transcoder it was given.
        until(async || rt.media.transfer(&t).await.unwrap().unwrap().local_path.is_some_and(|p| p.ends_with(".mp4"))).await;
        until(async || {
            let m = rt.dm.message(&placeholder).await.unwrap().unwrap().media.unwrap();
            m["name"].as_str() == Some("IMG_0002.mp4")
        })
        .await;
        assert_eq!((fake.probes.load(Ordering::SeqCst), fake.calls.load(Ordering::SeqCst)), (1, 1));
        let m = rt.dm.message(&placeholder).await.unwrap().unwrap().media.unwrap();
        assert_eq!((m["mime"].as_str(), m["size"].as_u64()), (Some("video/mp4"), Some(2_000)));
        rt.shutdown().await;
    }

    /// The app ended after the row of an upload took the video written
    /// anew and before its placeholder did: the next run tells the
    /// placeholder, with the picture and the length the platform reads of
    /// the new file, and does not write it anew again.
    #[tokio::test]
    async fn a_placeholder_behind_its_row_follows_it_with_the_new_video() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = MessengerConfig::new(dir.path().join("messenger"));
        let mut rt = runtime(&cfg, &Arc::new(MemorySecretStore::unlocked())).await;
        let backend = MemoryBackend::new("https://mem.example/a");
        use_memory(&mut rt, &backend);
        // What the platform reads of the file written anew.
        let written = VideoInfo { container: Container::Mp4, video: VideoCodec::H264, width: 854, height: 480, video_bps: 1_000_000, duration_ms: 60_007, ..phone_video() };
        let fake = FakeTranscoder::new(written, 2_000);
        use_transcoder(&mut rt, &fake);
        with_session(&rt).await;
        let outgoing = cfg.data_dir().join("outgoing");
        let copy = file_at(&outgoing.join("7a").join("IMG_0003.MOV"), 50_000);
        let mp4 = file_at(&outgoing.join("5e").join("IMG_0003.mp4"), 2_000);
        let (t, _) = video_left_by_the_last_run(&rt, &copy).await;
        assert!(rt.media.replace_file(&t, &mp4).await.unwrap().is_some());
        transfers::set_status(&rt.store, &t, transfers::ST_PAUSED, Some(transfers::REASON_INTERRUPTED)).await.unwrap();

        assert_eq!(rt.resume_interrupted().await.unwrap(), 1);
        until(async || status_of(&rt, &t).await == "done").await;
        let m = sent(&rt, &t).await;
        assert_eq!((m["name"].as_str(), m["mime"].as_str()), (Some("IMG_0003.mp4"), Some("video/mp4")));
        assert_eq!(m["size"].as_u64(), Some(2_000));
        assert_eq!(m["dim"], serde_json::json!([854, 480]));
        assert_eq!(m["duration_ms"].as_u64(), Some(60_007));
        assert_eq!(m["local_path"].as_str(), Some(mp4.to_string_lossy().as_ref()));
        assert_eq!(fake.calls.load(Ordering::SeqCst), 0, "not written anew again");
        assert!(!copy.parent().unwrap().exists(), "the copy of the source went");
        rt.shutdown().await;
    }
}
