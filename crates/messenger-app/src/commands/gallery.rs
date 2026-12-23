// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The phone's gallery in the sheet of the paperclip (ROO-110 1b): what
//! stands between the page and the gallery plugin
//! (`tauri-plugin-veydan-media`). The page never talks to the plugin; it
//! calls the commands here, as it does for pushes (push.rs), so no
//! capability names the plugin. A thumbnail goes to the page as an address
//! of the app's server of files, from the pool of thumbnails
//! (`MediaServer::thumb_url`), never as base64.
//!
//! Also the platform's decoder for the common formats of pictures
//! (`messenger_media::common`): on a phone a HEIC picked as a photo is
//! written as a JPEG by the plugin; a computer has none.
//!
//! On a computer the commands exist and say the gallery is not there: the
//! sheet of a computer is the system's file dialog.

use serde::Serialize;
#[cfg(mobile)]
use std::sync::Arc;
use veydan_core::{AppError, CmdResult};

#[cfg(mobile)]
use crate::media_server::MediaServer;
#[cfg(mobile)]
use tauri::Manager;
#[cfg(mobile)]
use tauri_plugin_veydan_media::VeydanMediaExt;

/// What a command answers where there is no gallery (a computer).
#[cfg_attr(mobile, allow(dead_code))]
const NO_GALLERY: &str = "the gallery of the phone is not here";

/// A photo or a video of the grid, as the page draws it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryItem {
    pub id: String,
    /// `image` or `video`.
    pub kind: String,
    /// The address `importPicked` takes: `content://` on Android, `ph://` on iOS.
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// Seconds, for a video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GalleryPage {
    pub items: Vec<GalleryItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GalleryAlbum {
    pub id: String,
    pub title: String,
    pub count: u32,
}

#[cfg(mobile)]
fn bridge(e: tauri_plugin_veydan_media::Error) -> AppError {
    AppError::Other(e.to_string())
}

/// `full`, `partial` or `denied`; asks nothing.
#[tauri::command]
pub async fn messenger_gallery_access(app: tauri::AppHandle) -> CmdResult<String> {
    #[cfg(mobile)]
    return app.veydan_media().access().await.map_err(bridge);
    #[cfg(not(mobile))]
    {
        let _ = app;
        Ok("denied".into())
    }
}

/// The user tapped «Разрешить доступ»: the system's question, or the app's
/// settings when it was refused for good. The access after it.
#[tauri::command]
pub async fn messenger_gallery_request(app: tauri::AppHandle) -> CmdResult<String> {
    #[cfg(mobile)]
    return app.veydan_media().request().await.map_err(bridge);
    #[cfg(not(mobile))]
    {
        let _ = app;
        Ok("denied".into())
    }
}

/// A page of the newest photos and videos after `cursor`.
#[tauri::command]
pub async fn messenger_gallery_recent(
    cursor: Option<String>,
    limit: u32,
    kind: Option<String>,
    album: Option<String>,
    app: tauri::AppHandle,
) -> CmdResult<GalleryPage> {
    #[cfg(mobile)]
    {
        let kind = kind.filter(|k| k == "image" || k == "video");
        let page = app
            .veydan_media()
            .recent(cursor.as_deref(), limit, kind.as_deref(), album.as_deref())
            .await
            .map_err(bridge)?;
        Ok(GalleryPage {
            items: page
                .items
                .into_iter()
                .map(|i| GalleryItem {
                    duration: i.duration_ms.map(|ms| ms as f64 / 1000.0),
                    id: i.id,
                    kind: i.kind,
                    path: i.path,
                    width: i.width,
                    height: i.height,
                })
                .collect(),
            cursor: page.cursor,
        })
    }
    #[cfg(not(mobile))]
    {
        let _ = (cursor, limit, kind, album, app);
        Ok(GalleryPage { items: vec![], cursor: None })
    }
}

#[tauri::command]
pub async fn messenger_gallery_albums(app: tauri::AppHandle) -> CmdResult<Vec<GalleryAlbum>> {
    #[cfg(mobile)]
    {
        let albums = app.veydan_media().albums().await.map_err(bridge)?;
        Ok(albums.into_iter().map(|a| GalleryAlbum { id: a.id, title: a.title, count: a.count }).collect())
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        Ok(vec![])
    }
}

/// The address of the thumbnail of an item of the grid, `side` pixels at
/// most: a JPEG of the plugin's in the app's cache, named from the pool of
/// thumbnails of the server of files. An item the app may no longer read
/// (a partial access that changed) is refused with `not_accessible`: the
/// plugin deleted what it kept of it, and its addresses answer 404.
#[tauri::command]
pub async fn messenger_gallery_thumb(uri: String, side: u32, app: tauri::AppHandle) -> CmdResult<String> {
    #[cfg(mobile)]
    {
        let server = app.state::<MediaServer>();
        match app.veydan_media().thumb(&uri, side).await.map_err(bridge)? {
            tauri_plugin_veydan_media::Thumb::File(path) => {
                server.thumb_url(&path).await.ok_or_else(|| AppError::Other("the server of files does not listen".into()))
            }
            tauri_plugin_veydan_media::Thumb::Gone(paths) => {
                server.forget_thumb(&paths);
                Err(AppError::Other(NOT_ACCESSIBLE.into()))
            }
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = (uri, side, app);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// What `messenger_gallery_thumb` refuses an item out of the access with.
#[cfg_attr(not(mobile), allow(dead_code))]
const NOT_ACCESSIBLE: &str = "not_accessible";

/// The page reads the gallery anew (it opened, or the app came back to the
/// screen: the access may have changed meanwhile): every address of a
/// thumbnail handed out before answers 404; the page asks those it shows
/// again, and each is asked of MediaStore with the access of now.
#[tauri::command]
pub async fn messenger_gallery_forget_thumbs(app: tauri::AppHandle) -> CmdResult<()> {
    #[cfg(mobile)]
    app.state::<MediaServer>().forget_thumbs();
    #[cfg(not(mobile))]
    let _ = app;
    Ok(())
}

/// Which of the items chosen in the grid (`content://media/`, iOS `ph://`) the
/// app may still read now, in their order: each asked of MediaStore by its
/// own row, whatever album or page the grid shows, so an item merely out of
/// the album in view stays chosen and one a changed partial access no longer
/// lets in leaves. What was kept of the others is deleted, its addresses 404.
#[tauri::command]
pub async fn messenger_gallery_readable(uris: Vec<String>, app: tauri::AppHandle) -> CmdResult<Vec<String>> {
    #[cfg(mobile)]
    {
        let (readable, gone) = app.veydan_media().readable(&uris).await.map_err(bridge)?;
        app.state::<MediaServer>().forget_thumb(&gone);
        Ok(readable)
    }
    #[cfg(not(mobile))]
    {
        let _ = (uris, app);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// Whether the app may use the camera, read of the system (the webview
/// never says it); `ask`: the user tapped «Разрешить доступ» on the tile of
/// the camera, the system's question or the app's settings first.
#[tauri::command]
pub async fn messenger_gallery_camera(ask: bool, app: tauri::AppHandle) -> CmdResult<bool> {
    #[cfg(mobile)]
    return app.veydan_media().camera(ask).await.map_err(bridge);
    #[cfg(not(mobile))]
    {
        let _ = (ask, app);
        Ok(false)
    }
}

/// The system camera, `photo` or `video`: the address of the shot for
/// `importPicked` (which deletes the shot once it is copied), `null` when
/// it was given up. `camera_denied`: the user refused the camera.
#[tauri::command]
pub async fn messenger_gallery_capture(kind: String, app: tauri::AppHandle) -> CmdResult<Option<String>> {
    #[cfg(mobile)]
    {
        let kind = if kind == "video" { "video" } else { "photo" };
        app.veydan_media().capture(kind).await.map_err(bridge)
    }
    #[cfg(not(mobile))]
    {
        let _ = (kind, app);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// The system's Photo Picker: what was picked (`content://`; iOS: `file://` URLs of
/// the plugin's copies), none when given up.
#[tauri::command]
pub async fn messenger_gallery_pick(multiple: bool, kind: String, app: tauri::AppHandle) -> CmdResult<Vec<String>> {
    #[cfg(mobile)]
    {
        let kind = match kind.as_str() {
            "image" | "video" => kind.as_str(),
            _ => "media",
        };
        app.veydan_media().pick_system(multiple, kind).await.map_err(bridge)
    }
    #[cfg(not(mobile))]
    {
        let _ = (multiple, kind, app);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// A picture larger than this is not a QR code of the page.
const MAX_PICTURE: usize = 4 << 20;

/// What the page wants to save, looked at before the phone sees it: a PNG
/// (`base64`) of `MAX_PICTURE` bytes at most, and the name it is saved
/// under — letters, digits, `-` and `_`, 64 at most, `.png` added.
/// Refused with `picture_bad`.
fn picture_to_save(png: &str, name: &str) -> CmdResult<String> {
    use base64::Engine;
    let bad = || AppError::Other("picture_bad".into());
    if png.len() > MAX_PICTURE / 3 * 4 + 4 {
        return Err(bad());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(png).map_err(|_| bad())?;
    if bytes.len() > MAX_PICTURE || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(bad());
    }
    let stem = name.strip_suffix(".png").unwrap_or(name);
    if stem.is_empty() || stem.len() > 64 || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(bad());
    }
    Ok(format!("{stem}.png"))
}

/// «Сохранить» of a QR code (ROO-297): the PNG the page drew, into the
/// phone's gallery, album Pictures/Veydan. A computer saves it where its
/// dialog says, from the page; this answers it has no gallery.
/// `storage_denied`: an Android 9 or older was not let write the storage.
#[tauri::command]
pub async fn messenger_gallery_save_picture(png: String, name: String, app: tauri::AppHandle) -> CmdResult<()> {
    let name = picture_to_save(&png, &name)?;
    #[cfg(mobile)]
    {
        app.veydan_media().save_picture(&png, &name).await.map_err(|e| {
            let e = e.to_string();
            AppError::Other(if e.contains("storage_denied") { "storage_denied".into() } else { e })
        })
    }
    #[cfg(not(mobile))]
    {
        let _ = (name, app);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// The file at `src` (one of the app's own, on this device) into the
/// phone's gallery, as `name` when the page offers one
/// (`messenger_media::download::for_gallery`: a photo or a video the
/// gallery keeps, a picture without its metadata — its clean copy is made
/// in `room` and goes once the gallery has it). `gallery_unsupported`: no
/// photo or video of a gallery; `storage_denied`: the user does not let
/// the app add to it. A computer has no gallery and says so.
pub async fn to_gallery(app: &tauri::AppHandle, src: std::path::PathBuf, name: Option<String>, room: std::path::PathBuf) -> CmdResult<()> {
    #[cfg(mobile)]
    {
        let ready = tokio::task::spawn_blocking(move || messenger_media::download::for_gallery(&src, name.as_deref(), &room))
            .await
            .map_err(AppError::io)?
            .map_err(|e| AppError::Other(e.to_string()))?;
        let saved = app.veydan_media().save_media(&ready.file, &ready.name, ready.mime).await;
        if let Some(dir) = ready.made {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
        saved.map_err(|e| {
            let e = e.to_string();
            AppError::Other(if e.contains("storage_denied") { "storage_denied".into() } else { e })
        })
    }
    #[cfg(not(mobile))]
    {
        let _ = (app, src, name, room);
        Err(AppError::Other(NO_GALLERY.into()))
    }
}

/// «В галерею» of a photo or a video of a message that is on this device:
/// into the phone's gallery (Android: Pictures/Veydan, a video
/// Movies/Veydan; iOS: the photo library), a picture without its
/// metadata, dated now, so it is the newest there. `name`: what the page
/// offers (a camera's day in it replaced by now). `err.not_downloaded`
/// while the file is not here; the rest as `to_gallery` says.
#[tauri::command]
pub async fn messenger_media_save_gallery(
    message_id: String,
    name: Option<String>,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, crate::MessengerState>,
) -> CmdResult<()> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        let rt = messenger.runtime_unlocked().await?;
        let src = rt
            .media_local_path(&message_id)
            .await
            .map_err(crate::commands::map_err)?
            .ok_or_else(|| AppError::Other("err.not_downloaded".into()))?;
        let room = rt.config().data_dir().join("gallery");
        to_gallery(&app, src, name, room).await
    })
    .await
}

/// The longer side of a frame `messenger_media_frame` makes, as poster.ts takes one.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
const FRAME_SIDE: u32 = 480;

/// A frame of the video of a message on this device, by the phone's own
/// decoders, as a `data:` url of a JPEG: the preview of a video that came
/// with none and that the WebView draws no frame of (a codec its engine
/// does not take; a user, 2026-12-18). Android only; `None` elsewhere (a
/// computer and iOS draw the frame in the page), for what is not a video
/// on this device, and when the phone cannot draw one either.
#[tauri::command]
pub async fn messenger_media_frame(
    message_id: String,
    app: tauri::AppHandle,
    messenger: tauri::State<'_, super::MessengerState>,
) -> CmdResult<Option<String>> {
    // Boxed: the bridge thread of Android carries only the box (`command_futures`).
    Box::pin(async move {
        #[cfg(target_os = "android")]
        {
            let rt = messenger.runtime_unlocked().await?;
            let Some((path, mime)) = rt.media_playable(&message_id).await.map_err(super::map_err)? else {
                return Ok(None);
            };
            if !mime.starts_with("video/") {
                return Ok(None);
            }
            Ok(app.veydan_media().frame(&path, FRAME_SIDE).await.ok().map(|f| format!("data:image/jpeg;base64,{}", f.jpeg)))
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (message_id, app, messenger);
            Ok(None)
        }
    })
    .await
}

/// Whether the phone hands `picked` (a path, as `picked_path` leaves it,
/// or an address) over to be copied in before anything reads it: Android's
/// `content://`; on iOS an item of the grid (`ph://`) or a file the plugin
/// wrote into the app's cache (a shot of the camera, a copy of the Photo
/// Picker). Such a file is the app's to copy into `outgoing/`, and only
/// that copy goes through the common step (a HEIC becomes a JPEG); the
/// scope of fs does not name it.
pub(crate) fn handed_over(app: &tauri::AppHandle, picked: &str) -> bool {
    #[cfg(target_os = "ios")]
    if app.veydan_media().handed_over(picked) {
        return true;
    }
    // A copy another app shared into Veydan (`veydan_shell::shares`): the
    // shell vouches for the path, the copy is read as a `content://` is.
    picked.starts_with("content://") || veydan_shell::shares::handed_over(app, picked)
}

/// What a handed-over `picked` is read from: on iOS an item of the grid is
/// written out as a file of the plugin first, which the caller forgets
/// once it is copied; anything else as it is.
pub(crate) async fn source_of(app: &tauri::AppHandle, picked: &str) -> CmdResult<String> {
    #[cfg(target_os = "ios")]
    return app.veydan_media().file_of(picked).await.map_err(bridge);
    #[cfg(not(target_os = "ios"))]
    {
        let _ = app;
        Ok(picked.to_string())
    }
}

/// The shot of the camera behind `picked`, once it is imported: its file
/// in the cache goes (the plugin deletes only a shot of `attach-capture`;
/// on iOS a copy of `attach-picked` too, the Photo Picker's or the grid's).
pub(crate) async fn forget_capture(app: &tauri::AppHandle, picked: &str) {
    #[cfg(target_os = "android")]
    if picked.starts_with("content://") && picked.contains(".fileprovider/") {
        let _ = app.veydan_media().forget_capture(picked).await;
    }
    #[cfg(target_os = "ios")]
    if !picked.starts_with(tauri_plugin_veydan_media::ASSET_SCHEME) && app.veydan_media().handed_over(picked) {
        let _ = app.veydan_media().forget_capture(picked).await;
    }
    #[cfg(not(mobile))]
    let _ = (app, picked);
}

/// The decoder of the platform for the common formats of pictures, kept
/// by the app for the chats and the channels alike
/// (`messenger_media::common::PlatformDecoder`); none on a computer (a
/// HEIC goes there as a file, as before).
///
/// On iOS (stage Э5b) it is ImageIO through the plugin, as `ImageDecoder`
/// is on Android. It is given only the app's own copy in `outgoing/`: the
/// shot, the pick and the item of the grid the plugin hands over are
/// copied there first (`handed_over`), as Android's `content://` is.
pub(crate) fn offer_decoder(app: &tauri::AppHandle) {
    #[cfg(mobile)]
    {
        let decoder: Arc<dyn messenger_media::common::PictureConverter> = Arc::new(PhoneDecoder(app.clone()));
        app.manage(messenger_media::common::PlatformDecoder(decoder));
    }
    #[cfg(not(mobile))]
    let _ = app;
}

/// The phone's decoder (`ImageDecoder` on Android, ImageIO on iOS), through the plugin.
#[cfg(mobile)]
struct PhoneDecoder(tauri::AppHandle);

#[cfg(mobile)]
#[async_trait::async_trait]
impl messenger_media::common::PictureConverter for PhoneDecoder {
    async fn to_jpeg(&self, src: &std::path::Path, dst: &std::path::Path, max_pixels: u64, quality: u8) -> Result<(), String> {
        self.0.veydan_media().convert(src, dst, max_pixels, quality).await.map_err(|e| e.to_string())
    }
}

/// The transcoder of the platform for the videos of a sending, kept by the
/// app for the chats and the channels alike
/// (`messenger_media::video::PlatformTranscoder`): the phone's own codecs
/// through the plugin (Android: Media3 Transformer; iOS: AVFoundation);
/// none on a computer, where a video goes as it is.
pub(crate) fn offer_transcoder(app: &tauri::AppHandle) {
    #[cfg(mobile)]
    {
        let transcoder: Arc<dyn messenger_media::video::VideoTranscoder> = Arc::new(PhoneTranscoder(app.clone()));
        app.manage(messenger_media::video::PlatformTranscoder(transcoder));
    }
    #[cfg(not(mobile))]
    let _ = app;
}

/// How long the phone is given to read what a video is: it reads the
/// file's index (and at most counts its samples), a few seconds on a slow
/// phone; longer is a phone that hangs, and the video goes as it is.
#[cfg(mobile)]
const PROBE_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// The limits on a phone (`messenger_media::video::drive`). A stall of two
/// minutes: the progress moves by a tenth of a per cent, a per cent at the
/// least (Media3), which takes a slow phone well under a minute even for an
/// hour of 4K.
#[cfg(mobile)]
const PHONE_LIMITS: messenger_media::video::PhoneLimits = messenger_media::video::PhoneLimits {
    poll: std::time::Duration::from_millis(500),
    ask: std::time::Duration::from_secs(5),
    cancel_wait: std::time::Duration::from_secs(10),
    stall: std::time::Duration::from_secs(120),
};

/// What a refusal of `videoTranscode` means: the message the phone's side
/// gave (`rejection`, exactly as it wrote it: the plugin's
/// `VIDEO_CANCELLED` and `VIDEO_INTERRUPTED`, which a computer does not
/// build), or else the error's text.
#[cfg_attr(not(mobile), allow(dead_code))]
fn transcode_error(rejection: Option<&str>, text: String) -> messenger_media::video::TranscodeError {
    use messenger_media::video::TranscodeError;
    match rejection {
        Some("cancelled") => TranscodeError::Cancelled,
        Some("interrupted") => TranscodeError::Interrupted,
        Some(why) => TranscodeError::Failed(why.to_string()),
        None => TranscodeError::Failed(text),
    }
}

/// The phone's codecs, through the plugin. The progress is asked of the
/// phone (`videoProgress`), the same on both phones; `PROBE_LIMIT` and
/// `PHONE_LIMITS` bound every wait.
#[cfg(mobile)]
struct PhoneTranscoder(tauri::AppHandle);

#[cfg(mobile)]
#[async_trait::async_trait]
impl messenger_media::video::VideoTranscoder for PhoneTranscoder {
    async fn probe(&self, src: &std::path::Path) -> Result<messenger_media::video::VideoInfo, String> {
        let info = tokio::time::timeout(PROBE_LIMIT, self.0.veydan_media().video_probe(src))
            .await
            .map_err(|_| format!("the phone did not read the file in {} s", PROBE_LIMIT.as_secs()))?
            .map_err(|e| e.to_string())?;
        serde_json::from_value(info).map_err(|e| format!("the phone's answer: {e}"))
    }

    async fn transcode(
        &self,
        src: &std::path::Path,
        dst: &std::path::Path,
        target: messenger_media::video::Target,
        progress: messenger_media::video::OnProgress,
        cancel: messenger_media::video::Cancel,
    ) -> Result<messenger_media::video::Transcoded, messenger_media::video::TranscodeError> {
        use messenger_media::video::{drive, Driven, TranscodeError, Transcoded};
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        if cancel.is_cancelled() {
            return Err(TranscodeError::Cancelled);
        }
        let id = format!("video-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let media = self.0.veydan_media();
        let asked = tauri_plugin_veydan_media::VideoTarget {
            short_side: target.short_side,
            max_fps: target.max_fps,
            video_bps: target.video_bps,
            audio_bps: target.audio_bps,
        };
        let call = media.video_transcode(&id, src, dst, asked);
        let id = id.as_str();
        let ask = move || async move { media.video_progress(id).await.ok() };
        let stop = move || async move {
            let _ = media.video_cancel(id).await;
        };
        let answer = match drive(call, ask, stop, &cancel, |p| progress(p), PHONE_LIMITS).await {
            Driven::Answered(answer) => answer.map_err(|e| transcode_error(e.rejection(), e.to_string())),
            Driven::Cancelled => Err(TranscodeError::Cancelled),
            // Never `Failed`: a stall must not send the original (an iPhone
            // app frozen and thawed sees its clock jump); the runtime writes
            // it anew from the start.
            Driven::Stalled => Err(TranscodeError::Interrupted),
        };
        match answer {
            Ok(done) => {
                progress(1000);
                Ok(Transcoded { width: done.width, height: done.height, duration_ms: done.duration_ms })
            }
            Err(e) => {
                // Whatever the phone left (one given up on may still write), and a file finished as the cancel came.
                let _ = tokio::fs::remove_file(dst).await;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    /// The words of the phone's refusal, as both phones write them.
    #[test]
    fn a_refusal_of_the_phone_is_read_by_its_word() {
        use messenger_media::video::TranscodeError;
        assert_eq!(transcode_error(Some("cancelled"), "media bridge: cancelled".into()), TranscodeError::Cancelled);
        assert_eq!(transcode_error(Some("interrupted"), "media bridge: interrupted".into()), TranscodeError::Interrupted);
        assert_eq!(
            transcode_error(Some("ERROR_CODE_DECODING_FAILED: decoder"), "x".into()),
            TranscodeError::Failed("ERROR_CODE_DECODING_FAILED: decoder".into())
        );
        // Only the whole word: a reason that holds it is a failure.
        assert!(matches!(transcode_error(Some("not cancelled"), "x".into()), TranscodeError::Failed(_)));
        assert_eq!(transcode_error(None, "media bridge: the webview is unreachable".into()), TranscodeError::Failed("media bridge: the webview is unreachable".into()));
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn only_a_png_of_a_plain_name_is_saved() {
        let png = b64(b"\x89PNG\r\n\x1a\n rest");
        assert_eq!(picture_to_save(&png, "veydan-qr").unwrap(), "veydan-qr.png");
        assert_eq!(picture_to_save(&png, "veydan_qr_2.png").unwrap(), "veydan_qr_2.png");
        // Not a PNG, not base64, too large.
        assert!(picture_to_save(&b64(b"GIF89a"), "qr").is_err());
        assert!(picture_to_save("not base64!", "qr").is_err());
        let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
        big.resize(MAX_PICTURE + 1, 0);
        assert!(picture_to_save(&b64(&big), "qr").is_err());
        // A name is a word: no folder, no other extension, not empty.
        for name in ["", ".png", "../qr", "qr/x", "qr.jpg", "qr name", "я", &"a".repeat(65)] {
            assert!(picture_to_save(&png, name).is_err(), "{name:?}");
        }
    }
}
