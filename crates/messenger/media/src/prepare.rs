// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A file made ready before its upload, the same for a chat, a group and
//! a channel: a photo made smaller to the level the user chose
//! (`PhotoQuality`: SD by default, HD, or the file as it is), the size a
//! picture is shown at, the small preview the message carries (`thumb`),
//! and the frame of a video the UI took (`Poster`). Only pixels go:
//! nothing of the source survives in what is made here.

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
    let img = messenger_avatar::decode(bytes).ok()?;
    THUMB_SIDES
        .into_iter()
        .map(|side| messenger_avatar::preview_jpeg(&img, side))
        .find(|j| j.len() <= MAX_THUMB_BYTES)
        .map(|j| B64.encode(j))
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

/// The photo at `path` made smaller to `quality`, when that is worth it:
/// a still JPEG, PNG or WebP whose longer side is over the level's side
/// or whose file is over the level's largest file, written again as a
/// JPEG of the level's quality that is smaller than the file (never
/// larger in its sides). The JPEG and its size; `None` to send the file
/// as it is (always for `full`; also when it cannot be decoded). It
/// decodes: called off the runtime's threads.
pub fn smaller_photo(path: &Path, quality: PhotoQuality) -> Option<(Vec<u8>, (u32, u32))> {
    let (side, jpeg_quality, max_bytes) = quality.bounds()?;
    let len = std::fs::metadata(path).ok()?.len();
    if len > messenger_avatar::MAX_INPUT_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if !messenger_avatar::still_photo(&bytes) {
        return None;
    }
    let (w, h) = messenger_avatar::upright_size(&bytes)?;
    if w.max(h) <= side && len <= max_bytes {
        return None;
    }
    let img = messenger_avatar::decode(&bytes).ok()?;
    let jpeg = messenger_avatar::photo_jpeg(&img, side, jpeg_quality);
    let size = messenger_avatar::upright_size(&jpeg)?;
    ((jpeg.len() as u64) < len).then_some((jpeg, size))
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

    /// A picture that can be seen through goes as it is at every level:
    /// a JPEG would lose what is behind it.
    #[test]
    fn a_picture_with_alpha_goes_as_it_is() {
        let (w, h) = (2700u32, 1800u32);
        let png = messenger_avatar::png_of_rgba(w, h, &pixels(w, h, true)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = written(&dir, "alpha.png", &png);
        for q in LEVELS {
            assert_eq!(smaller_photo(&path, q), None, "{q:?}");
        }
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
