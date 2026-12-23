// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Bridge to the phone's gallery for the sheet of the paperclip (ROO-110,
//! stage 1b; internal/platform-spec.md 13.4).
//!
//! The Kotlin side reads MediaStore (pages of the newest photos and videos
//! by a cursor, the albums), writes thumbnails as files into the app's
//! cache, starts the system camera and the system's Photo Picker, and
//! writes a HEIC photo anew as a JPEG with the phone's own decoder. It
//! reads rows, never whole files, and asks the user for nothing before a
//! tap. It also hands a text to another app (the system's list of apps,
//! SMS, a letter) for «Поделиться» (ROO-173), and puts a picture of the
//! app (a QR code of «Сохранить», ROO-297) into the gallery, and writes a
//! picked video anew at the level of a sending with the phone's own codecs
//! (`video_*`: H.264 + AAC in MP4). The app's Rust code calls it; nothing
//! is open to the page.
//!
//! On iOS the Swift side (`ios/`, stage Э5b) takes the same commands and
//! answers the same JSON with PhotoKit, `UIImagePickerController`,
//! `PHPickerViewController`, ImageIO and `UIActivityViewController`. What
//! differs is what an address is: an item of the grid is `ph://<the
//! asset's local identifier>`, which no file names, and the camera's shot
//! and the Photo Picker's copies are `file://` URLs of files the plugin
//! wrote into the app's cache ([`HANDED_DIRS`]). Both are the phone's to
//! hand over, as a `content://` is on Android: the app copies them in
//! ([`VeydanMedia::handed_over`], [`VeydanMedia::file_of`]) and lets the
//! plugin delete its file after ([`VeydanMedia::forget_capture`]).
//!
//! The plugin knows nothing about the messenger; it carries strings.

#![cfg(any(target_os = "android", target_os = "ios"))]

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{
    plugin::{Builder, PluginHandle, TauriPlugin},
    Manager, Runtime,
};

#[cfg(target_os = "android")]
const PLUGIN_IDENTIFIER: &str = "net.veydan.media";

// The Swift side's entry (`@_cdecl("init_plugin_veydan_media")` in
// ios/Sources/VeydanMedia/VeydanMediaPlugin.swift), which makes the plugin.
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_veydan_media);

/// The folders of the app's cache (Tauri's `app_cache_dir`, which on iOS
/// is `Library/Caches/<bundle id>`) the Swift side writes what it hands
/// over into: the camera's shots, the copies of the Photo Picker and of the
/// items of the grid. A file there is read once, copied in by the app, and
/// deleted by the plugin; the folders are emptied when the app starts.
#[cfg(target_os = "ios")]
pub const HANDED_DIRS: &[&str] = &["attach-capture", "attach-picked"];

/// The scheme of an item of the grid on iOS: a PhotoKit asset by its local
/// identifier, written out as a file only when it is imported.
#[cfg(target_os = "ios")]
pub const ASSET_SCHEME: &str = "ph://";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("media bridge: {0}")]
    Invoke(#[from] tauri::plugin::mobile::PluginInvokeError),
    /// An item of the grid that gave no file (iOS): the app may no longer
    /// read it, or the phone could not write it out.
    #[error("not_accessible")]
    NotAccessible,
}

impl Error {
    /// The message of the phone's refusal, as its side wrote it
    /// (`invoke.reject("cancelled")`): `None` for an error of the bridge itself.
    pub fn rejection(&self) -> Option<&str> {
        match self {
            Error::Invoke(tauri::plugin::mobile::PluginInvokeError::InvokeRejected(e)) => e.message.as_deref(),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What the grid may show: `full`, `partial` (what the user chose,
/// Android 14+), `denied`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Access {
    pub access: String,
}

/// One photo or video of the grid.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    /// `image` or `video`.
    pub kind: String,
    /// The address the import reads: `content://` on Android, `ph://` on iOS.
    pub path: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// A page of the grid; `cursor` is where the next one starts, none after the last.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Page {
    pub items: Vec<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub count: u32,
}

#[derive(Deserialize)]
struct Albums {
    albums: Vec<Album>,
}

#[derive(Deserialize)]
struct CameraAnswer {
    granted: bool,
}

#[derive(Deserialize)]
struct PathAnswer {
    path: Option<String>,
}

/// What `thumb` answers: the file, or what was kept of an item the app
/// may no longer read (deleted already).
#[derive(Deserialize)]
struct ThumbAnswer {
    path: Option<String>,
    #[serde(default)]
    gone: Vec<String>,
}

/// The thumbnail of an item of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Thumb {
    /// Its file in `cacheDir/attach-thumbs/`.
    File(PathBuf),
    /// The app may no longer read the item (a partial access that changed):
    /// its thumbnails kept on the disk were deleted, these were their files.
    Gone(Vec<PathBuf>),
}

/// What `readable` answers: the addresses still readable, and the files of
/// the thumbnails deleted of the others.
#[derive(Deserialize)]
struct ReadableAnswer {
    #[serde(default)]
    readable: Vec<String>,
    #[serde(default)]
    gone: Vec<String>,
}

#[derive(Deserialize)]
struct PathsAnswer {
    paths: Vec<String>,
}

/// A frame of a video (`frame`): a JPEG as base64, and the size of the
/// video as it is shown.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VideoFrame {
    pub jpeg: String,
    pub width: u32,
    pub height: u32,
}

/// What a level asks of a video written anew (`video_transcode`): the
/// shorter side, frames a second, bits a second of the picture and of the
/// sound, at most.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoTarget {
    pub short_side: u32,
    pub max_fps: u32,
    pub video_bps: u32,
    pub audio_bps: u32,
}

/// A video written anew: the picture as it is shown, and how long it is.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoTranscoded {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
}

#[derive(Deserialize)]
struct PermilleAnswer {
    #[serde(default)]
    permille: u16,
}

/// The phone's refusal of a transcode the app cancelled (`video_cancel`).
pub const VIDEO_CANCELLED: &str = "cancelled";
/// The phone's refusal of a transcode the system stopped before its end
/// (iOS: the time in the background was taken away).
pub const VIDEO_INTERRUPTED: &str = "interrupted";

/// Access to the gallery bridge.
pub struct VeydanMedia<R: Runtime> {
    handle: PluginHandle<R>,
    /// The app's cache, where the Swift side writes what it hands over.
    #[cfg(target_os = "ios")]
    cache: Option<PathBuf>,
}

impl<R: Runtime> VeydanMedia<R> {
    async fn call<T: DeserializeOwned>(&self, command: &str, payload: impl Serialize) -> Result<T> {
        Ok(self.handle.run_mobile_plugin_async(command, payload).await?)
    }

    /// Whether `src` (a path, as `veydan_shell::picked_path` leaves it, or
    /// an address) is what the phone hands over to be copied in, as a
    /// `content://` is on Android: an item of the grid (`ph://`), or a file
    /// right in one of [`HANDED_DIRS`] (one folder deeper for a copy of the
    /// Photo Picker, which keeps the name the user's photo had), once links
    /// and `..` are resolved.
    #[cfg(target_os = "ios")]
    pub fn handed_over(&self, src: &str) -> bool {
        if src.starts_with(ASSET_SCHEME) {
            return true;
        }
        let Some(cache) = self.cache.as_deref() else { return false };
        handed_file(cache, Path::new(src))
    }

    /// The file to read `src` from: an item of the grid written out into
    /// `attach-picked/` first (the original of the photo or the video, as
    /// the phone keeps it: a HEIC stays a HEIC), anything else as it is.
    /// Refused with `not_accessible` when the app may no longer read it.
    #[cfg(target_os = "ios")]
    pub async fn file_of(&self, src: &str) -> Result<String> {
        if !src.starts_with(ASSET_SCHEME) {
            return Ok(src.to_string());
        }
        let a: PathAnswer = self.call("export", serde_json::json!({ "uri": src })).await?;
        let url = a.path.filter(|p| !p.is_empty()).ok_or(Error::NotAccessible)?;
        Ok(file_url_path(&url).unwrap_or(url))
    }

    /// The access now; asks nothing.
    pub async fn access(&self) -> Result<String> {
        Ok(self.call::<Access>("access", ()).await?.access)
    }

    /// The system's question (or the app's settings, when the user refused
    /// for good); the access after it.
    pub async fn request(&self) -> Result<String> {
        Ok(self.call::<Access>("request", ()).await?.access)
    }

    /// The newest photos and videos after `cursor`; `kind` `image`/`video`
    /// or both, `album` a bucket of [`VeydanMedia::albums`].
    pub async fn recent(&self, cursor: Option<&str>, limit: u32, kind: Option<&str>, album: Option<&str>) -> Result<Page> {
        let args = serde_json::json!({ "cursor": cursor, "limit": limit, "kind": kind, "album": album });
        self.call("recent", args).await
    }

    pub async fn albums(&self) -> Result<Vec<Album>> {
        Ok(self.call::<Albums>("albums", ()).await?.albums)
    }

    /// The file of the thumbnail of an item, `side` pixels at most, in
    /// `cacheDir/attach-thumbs/`; asked of MediaStore anew each time, so an
    /// item out of the access now gives `Thumb::Gone`, never a file kept
    /// from before.
    pub async fn thumb(&self, uri: &str, side: u32) -> Result<Thumb> {
        let a: ThumbAnswer = self.call("thumb", serde_json::json!({ "uri": uri, "side": side })).await?;
        Ok(match a.path {
            Some(path) => Thumb::File(PathBuf::from(path)),
            None => Thumb::Gone(a.gone.into_iter().map(PathBuf::from).collect()),
        })
    }

    /// Which of `uris` (items of the grid) the app may still read, each
    /// asked of MediaStore by its own row whatever the grid shows; and the
    /// files of the thumbnails deleted of the others.
    pub async fn readable(&self, uris: &[String]) -> Result<(Vec<String>, Vec<PathBuf>)> {
        let a: ReadableAnswer = self.call("readable", serde_json::json!({ "uris": uris })).await?;
        Ok((a.readable, a.gone.into_iter().map(PathBuf::from).collect()))
    }

    /// Whether the app may use the camera, read of the system; with `ask`,
    /// the system's question first (or the app's settings, when the user
    /// refused for good).
    pub async fn camera(&self, ask: bool) -> Result<bool> {
        Ok(self.call::<CameraAnswer>("camera", serde_json::json!({ "ask": ask })).await?.granted)
    }

    /// The system camera (`photo` or `video`): the `content://` address of
    /// the shot (iOS: the `file://` URL of its file in `attach-capture/`),
    /// `None` when it was given up. Refused with `camera_denied` or
    /// `no_camera_app`.
    pub async fn capture(&self, kind: &str) -> Result<Option<String>> {
        Ok(self.call::<PathAnswer>("capture", serde_json::json!({ "kind": kind })).await?.path)
    }

    /// The shot at `uri` was imported: its file in the cache goes. Anything
    /// that is not a shot of `attach-capture` is left alone. On iOS a copy
    /// of `attach-picked` goes too (the Photo Picker's and the grid's: the
    /// app holds its own copy then), given as a path or a `file://` URL.
    pub async fn forget_capture(&self, uri: &str) -> Result<()> {
        self.call::<serde_json::Value>("forgetCapture", serde_json::json!({ "uri": uri })).await.map(|_| ())
    }

    /// The system's Photo Picker; the addresses picked, none when given up
    /// (iOS: `file://` URLs of the copies in `attach-picked/`).
    pub async fn pick_system(&self, multiple: bool, kind: &str) -> Result<Vec<String>> {
        Ok(self.call::<PathsAnswer>("pickSystem", serde_json::json!({ "multiple": multiple, "kind": kind })).await?.paths)
    }

    /// The photo at `src` written as a JPEG of `quality` at `dst`: upright,
    /// at most `max_pixels`, its pixels alone.
    pub async fn convert(&self, src: &Path, dst: &Path, max_pixels: u64, quality: u8) -> Result<()> {
        let args = serde_json::json!({
            "src": src.to_string_lossy(),
            "dst": dst.to_string_lossy(),
            "maxPixels": max_pixels,
            "quality": quality,
        });
        self.call::<serde_json::Value>("convert", args).await.map(|_| ())
    }

    /// A frame of the video file at `src` by the phone's own decoders, `side`
    /// pixels at most on its longer side (Android: MediaMetadataRetriever),
    /// for a video the webview draws none of. Refused when the phone cannot
    /// read it; iOS has no such command (its WebKit draws the frame).
    pub async fn frame(&self, src: &Path, side: u32) -> Result<VideoFrame> {
        let args = serde_json::json!({ "src": src.to_string_lossy(), "side": side });
        self.call("frame", args).await
    }

    /// What the video file at `src` is, read by the phone (Android:
    /// MediaExtractor; iOS: AVFoundation): the JSON of the app's
    /// `VideoInfo` (`container`, `video`, `width`, `height`, `rotation`,
    /// `fps`, `videoBps`, `hdr`, `audio`, `durationMs`), as it came.
    /// Refused when the phone does not read it.
    pub async fn video_probe(&self, src: &Path) -> Result<serde_json::Value> {
        self.call("videoProbe", serde_json::json!({ "src": src.to_string_lossy() })).await
    }

    /// The video at `src` written anew at `dst` with the phone's own codecs
    /// (Android: Media3 Transformer; iOS: AVFoundation) as H.264 + AAC in
    /// MP4 with its index first, as `target` asks. `id` names it for
    /// [`VeydanMedia::video_cancel`] and [`VeydanMedia::video_progress`].
    /// Refused with [`VIDEO_CANCELLED`] after a cancel, with
    /// [`VIDEO_INTERRUPTED`] when the system stopped it (iOS), with a short
    /// reason when the phone could not ([`Error::rejection`]); nothing is
    /// left at `dst` then.
    pub async fn video_transcode(&self, id: &str, src: &Path, dst: &Path, target: VideoTarget) -> Result<VideoTranscoded> {
        let args = serde_json::json!({
            "id": id,
            "src": src.to_string_lossy(),
            "dst": dst.to_string_lossy(),
            "shortSide": target.short_side,
            "maxFps": target.max_fps,
            "videoBps": target.video_bps,
            "audioBps": target.audio_bps,
        });
        self.call("videoTranscode", args).await
    }

    /// How far the transcode `id` is, in parts of a thousand; 0 when
    /// nothing runs under it (the phone keeps the last of the ones that
    /// ended for a while).
    pub async fn video_progress(&self, id: &str) -> Result<u16> {
        Ok(self.call::<PermilleAnswer>("videoProgress", serde_json::json!({ "id": id })).await?.permille.min(1000))
    }

    /// Stops the transcode `id`: its [`VeydanMedia::video_transcode`] is
    /// refused with [`VIDEO_CANCELLED`] once its file is gone. Answers at
    /// once, also when nothing runs under it; a cancel that comes before
    /// its transcode stops it as it starts.
    pub async fn video_cancel(&self, id: &str) -> Result<()> {
        self.call::<serde_json::Value>("videoCancel", serde_json::json!({ "id": id })).await.map(|_| ())
    }

    /// `text` into another app: `send` the system's list of apps, `sms`
    /// the SMS app without an addressee, `mail` a letter with `subject`.
    /// Refused with `no_app` when the phone has none for it.
    pub async fn share_text(&self, via: &str, text: &str, subject: Option<&str>) -> Result<()> {
        let args = serde_json::json!({ "via": via, "text": text, "subject": subject });
        self.call::<serde_json::Value>("shareText", args).await.map(|_| ())
    }

    /// A PNG (`base64`) into the gallery, album Pictures/Veydan, as `name`.
    /// Android 9 and older ask to write the storage first: refused with
    /// `storage_denied` when the user says no.
    pub async fn save_picture(&self, base64: &str, name: &str) -> Result<()> {
        let args = serde_json::json!({ "data": base64, "name": name });
        self.call::<serde_json::Value>("savePicture", args).await.map(|_| ())
    }

    /// The photo or the video at `path` (a file of the app's own folders,
    /// only read) into the gallery as `name`: Android keeps a picture in
    /// Pictures/Veydan and a video in Movies/Veydan, iOS adds it to the
    /// photo library, dated now. `mime` is what the file is (`image/…`,
    /// `video/…`). Refused with `storage_denied` when the user does not
    /// let the app add to the gallery (iOS; Android 9 and older).
    pub async fn save_media(&self, path: &std::path::Path, name: &str, mime: &str) -> Result<()> {
        let args = serde_json::json!({ "path": path.to_string_lossy(), "name": name, "mime": mime });
        self.call::<serde_json::Value>("saveMedia", args).await.map(|_| ())
    }
}

/// `app.veydan_media()`.
pub trait VeydanMediaExt<R: Runtime> {
    fn veydan_media(&self) -> &VeydanMedia<R>;
}

impl<R: Runtime, T: Manager<R>> VeydanMediaExt<R> for T {
    fn veydan_media(&self) -> &VeydanMedia<R> {
        self.state::<VeydanMedia<R>>().inner()
    }
}

/// The path a `file://` URL names (the Swift side answers URLs), `None`
/// for anything else.
#[cfg(target_os = "ios")]
fn file_url_path(src: &str) -> Option<String> {
    if !src.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("file://")) {
        return None;
    }
    let path = tauri::Url::parse(src).ok()?.to_file_path().ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Whether `path` is a file the Swift side handed over: right in one of
/// [`HANDED_DIRS`] of `cache`, or in a folder of its own there (a copy of
/// the Photo Picker under the user's name for it), once resolved.
#[cfg(target_os = "ios")]
fn handed_file(cache: &Path, path: &Path) -> bool {
    let (Ok(real), Ok(cache)) = (std::fs::canonicalize(path), std::fs::canonicalize(cache)) else {
        return false;
    };
    if !real.is_file() {
        return false;
    }
    let parent = real.parent();
    let grand = parent.and_then(Path::parent);
    HANDED_DIRS.iter().any(|dir| {
        let dir = cache.join(dir);
        parent == Some(dir.as_path()) || grand == Some(dir.as_path())
    })
}

/// The app's cache on iOS under the bundle's own identifier, where the Swift
/// side writes (`Cache.root`). Tauri's `app_cache_dir` takes the identifier
/// of the config instead; an app signed under another name — a sideloaded
/// build carries the team in its name, `net.veydan.mobile.<team>` — keeps
/// its cache under that name, and every photo of the grid was refused as
/// "not picked" (2026-11-04).
#[cfg(target_os = "ios")]
fn ios_cache_dir<R: Runtime>(app: &tauri::AppHandle<R>) -> Option<PathBuf> {
    let id = objc2_foundation::NSBundle::mainBundle().bundleIdentifier()?.to_string();
    Some(app.path().cache_dir().ok()?.join(id))
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("veydan-media")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let media = VeydanMedia { handle: api.register_android_plugin(PLUGIN_IDENTIFIER, "VeydanMediaPlugin")? };
            #[cfg(target_os = "ios")]
            let media = VeydanMedia {
                handle: api.register_ios_plugin(init_plugin_veydan_media)?,
                cache: ios_cache_dir(app).or_else(|| app.path().app_cache_dir().ok()),
            };
            app.manage(media);
            Ok(())
        })
        .build()
}
