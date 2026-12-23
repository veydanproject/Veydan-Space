// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A picture without what it tells about the shot, its pixels untouched.
//!
//! A photo sent or saved at its full size keeps the bytes of the camera:
//! where it was taken, when, with what, a thumbnail of it, the comments
//! and the history of the editors that touched it. `clean` takes all of
//! that out without decoding a pixel: the coded picture and everything a
//! viewer needs to show it as it was (its colour profile, its colour
//! transform, its animation) are copied as they are, so the picture shown
//! stays the same to the bit.
//!
//! - JPEG: SOI, the JFIF header (without a thumbnail), the ICC profile, the Adobe segment (the
//!   colour transform of a CMYK picture), the tables, the frames and the
//!   scans with their data are kept; EXIF, XMP, every other APPn segment
//!   and the comments go, and so does everything after EOI (the video of
//!   a motion photo, the other pictures of a multi-picture file).
//! - PNG: the critical chunks, colour and HDR signalling, and animation
//!   are kept; the text chunks, the time, EXIF and every other ancillary
//!   chunk go, with the bytes after IEND. A critical chunk not known here
//!   leaves the file alone.
//! - WebP: the picture chunks, the profile and the animation are kept,
//!   EXIF, XMP and unknown chunks go, the flags of the extended header and
//!   the size of the RIFF are set to what is left.
//! - GIF: the frames, their graphic control and plain text, and the
//!   application extensions of looping and colour are kept; comments and
//!   every other application extension (XMP among them) go.
//!
//! The orientation is the one thing of EXIF a picture needs to be shown
//! the right way up. When the first EXIF block of a file turns or mirrors
//! the picture, a minimal record of that one tag is written in its place;
//! a file whose only EXIF block already is that record is clean.
//!
//! The bytes are walked once and copied at most once. Whatever cannot be
//! followed to its end (a length past the end, a structure not known
//! here) is `Unknown`: nothing is taken out of it, and nothing is said
//! about what it holds.

use std::ops::Range;

/// What `clean` found in the bytes of a picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleaned {
    /// Not a picture of a format known here (JPEG, PNG, WebP, GIF), or one
    /// whose structure could not be followed to its end: nothing was taken
    /// out, nothing is promised.
    Unknown,
    /// A picture of a known format with nothing to take out: the bytes are
    /// clean as they are.
    Clean,
    /// The same picture without its metadata.
    Stripped(Vec<u8>),
}

/// The picture in `bytes` without its metadata, its pixels and the way
/// they are shown left as they are.
pub fn clean(bytes: &[u8]) -> Cleaned {
    let cleaned = if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg(bytes)
    } else if bytes.starts_with(PNG_SIGNATURE) {
        png(bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        webp(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        gif(bytes)
    } else {
        None
    };
    cleaned.unwrap_or(Cleaned::Unknown)
}

/// The result of a walk that reached the end: the bytes unchanged, or the
/// new ones.
fn cleaned(changed: Option<Vec<u8>>) -> Cleaned {
    match changed {
        None => Cleaned::Clean,
        Some(bytes) => Cleaned::Stripped(bytes),
    }
}

/// The output of a walk. As long as everything kept is the source from its
/// start on, nothing is copied; the first part left out or written anew
/// makes the one copy.
struct Out<'a> {
    src: &'a [u8],
    /// The length of the source the output still is, while it is one.
    same: usize,
    buf: Option<Vec<u8>>,
}

impl<'a> Out<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            same: 0,
            buf: None,
        }
    }

    /// Keeps a part of the source; the walks give only parts they checked.
    fn keep(&mut self, range: Range<usize>) {
        if self.buf.is_none() && range.start == self.same {
            self.same = range.end;
            return;
        }
        let src = self.src;
        self.copy()
            .extend_from_slice(src.get(range).unwrap_or_default());
    }

    /// Writes bytes that are not in the source.
    fn put(&mut self, bytes: &[u8]) {
        self.copy().extend_from_slice(bytes);
    }

    fn copy(&mut self) -> &mut Vec<u8> {
        let (src, same) = (self.src, self.same);
        self.buf.get_or_insert_with(|| {
            let mut buf = Vec::with_capacity(src.len() + 64);
            buf.extend_from_slice(src.get(..same).unwrap_or_default());
            buf
        })
    }

    /// `None` when the output is the whole source as it is.
    fn finish(self) -> Option<Vec<u8>> {
        match self.buf {
            Some(buf) => Some(buf),
            None if self.same == self.src.len() => None,
            None => Some(self.src.get(..self.same).unwrap_or_default().to_vec()),
        }
    }
}

// ---------------------------------------------------------------------------
// The orientation of EXIF.

/// The EXIF tag of the orientation.
const ORIENTATION: u16 = 0x0112;

/// The minimal EXIF of an orientation: a big-endian TIFF header, one IFD
/// with that one tag (a SHORT), no next IFD.
fn minimal_tiff(orientation: u16) -> [u8; 26] {
    let [hi, lo] = orientation.to_be_bytes();
    let [t0, t1] = ORIENTATION.to_be_bytes();
    [
        b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 1, t0, t1, 0, 3, 0, 0, 0, 1, hi, lo, 0, 0, 0, 0, 0, 0,
    ]
}

/// The orientation a TIFF structure (the body of EXIF) gives its picture,
/// when it turns or mirrors it (2..=8). Anything not read to the tag, or a
/// tag of another type, is no orientation.
fn turned(tiff: &[u8]) -> Option<u16> {
    let big = match tiff.get(..4)? {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let b = tiff.get(at..at.checked_add(2)?)?;
        Some(if big {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    };
    let u32_at = |at: usize| {
        let b = tiff.get(at..at.checked_add(4)?)?;
        let b = [b[0], b[1], b[2], b[3]];
        Some(if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };
    let ifd = usize::try_from(u32_at(4)?).ok()?;
    let count = usize::from(u16_at(ifd)?);
    for i in 0..count {
        let entry = ifd.checked_add(2 + 12 * i)?;
        if u16_at(entry)? != ORIENTATION {
            continue;
        }
        if u16_at(entry + 2)? != 3 || u32_at(entry + 4)? != 1 {
            return None;
        }
        let value = u16_at(entry + 8)?;
        return (2..=8).contains(&value).then_some(value);
    }
    None
}

/// What becomes of one EXIF block.
enum ExifStep {
    /// It is the minimal record already.
    Keep,
    /// The minimal record of this orientation goes in its place.
    Write(u16),
    /// It goes with nothing in its place.
    Drop,
}

/// The EXIF blocks of a file: the first one tells the orientation, every
/// other goes.
#[derive(Default)]
struct Exif {
    seen: bool,
}

impl Exif {
    fn step(&mut self, tiff: &[u8]) -> ExifStep {
        if std::mem::replace(&mut self.seen, true) {
            return ExifStep::Drop;
        }
        match turned(tiff) {
            Some(o) if tiff == &minimal_tiff(o)[..] => ExifStep::Keep,
            Some(o) => ExifStep::Write(o),
            None => ExifStep::Drop,
        }
    }
}

// ---------------------------------------------------------------------------
// JPEG.

/// The APP1 segment of the minimal EXIF.
fn exif_app1(orientation: u16) -> Vec<u8> {
    let mut segment = vec![0xFF, 0xE1, 0, 2 + 6 + 26];
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(&minimal_tiff(orientation));
    segment
}

/// The body of a JFIF header up to the size of its thumbnail: identifier,
/// version, units, densities, and the two sides of the thumbnail.
const JFIF_PLAIN: usize = 14;

/// The JFIF header of `body` without a thumbnail.
fn jfif_app0(body: &[u8]) -> Vec<u8> {
    let mut segment = vec![0xFF, 0xE0, 0, 2 + JFIF_PLAIN as u8];
    segment.extend_from_slice(body.get(..12).unwrap_or_default());
    segment.extend_from_slice(&[0, 0]);
    segment
}

fn jpeg(b: &[u8]) -> Option<Cleaned> {
    let mut out = Out::new(b);
    out.keep(0..2);
    let mut exif = Exif::default();
    let (mut frame, mut scan) = (false, false);
    let mut at = 2;
    loop {
        let start = at;
        if *b.get(at)? != 0xFF {
            return None;
        }
        // Fill bytes may stand before a marker; they go with its segment.
        while *b.get(at + 1)? == 0xFF {
            at += 1;
        }
        let marker = *b.get(at + 1)?;
        let after = at + 2;
        match marker {
            0xD9 if frame && scan => {
                out.keep(start..after);
                return Some(cleaned(out.finish()));
            }
            // A restart outside a scan and TEM have no length.
            0xD0..=0xD7 | 0x01 => {
                out.keep(start..after);
                at = after;
                continue;
            }
            // A stuffed zero outside a scan, a second SOI, EOI before a picture.
            0x00 | 0xD8 | 0xD9 => return None,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*b.get(after)?, *b.get(after + 1)?]));
        let end = after + len;
        let body = b.get(after + 2..end)?;
        match marker {
            // The JFIF header, without the thumbnail it may carry.
            0xE0 if body.starts_with(b"JFIF\0") => match body.get(..JFIF_PLAIN) {
                Some(plain) if body.len() > JFIF_PLAIN || plain[12..] != [0, 0] => {
                    out.put(&jfif_app0(plain))
                }
                _ => out.keep(start..end),
            },
            0xE1 => {
                if let Some(tiff) = body.strip_prefix(b"Exif\0\0") {
                    match exif.step(tiff) {
                        ExifStep::Keep => out.keep(start..end),
                        ExifStep::Write(o) => out.put(&exif_app1(o)),
                        ExifStep::Drop => {}
                    }
                }
            }
            0xE2 if body.starts_with(b"ICC_PROFILE\0") => out.keep(start..end),
            0xEE if body.starts_with(b"Adobe") => out.keep(start..end),
            // Every other APPn and the comments.
            0xE0..=0xEF | 0xFE => {}
            // The frames of every process but the reserved and lossless JPEG-LS ones.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                frame = true;
                out.keep(start..end);
            }
            // DHT, DAC, DQT, DNL, DRI.
            0xC4 | 0xCC | 0xDB | 0xDC | 0xDD => out.keep(start..end),
            0xDA if frame => {
                scan = true;
                let data_end = scan_end(b, end)?;
                out.keep(start..data_end);
                at = data_end;
                continue;
            }
            _ => return None,
        }
        at = end;
    }
}

/// Where the coded data of a scan that starts at `from` ends: at the first
/// marker that is not a stuffed zero, a restart or a fill byte.
fn scan_end(b: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    loop {
        let ff = at + b.get(at..)?.iter().position(|&x| x == 0xFF)?;
        match *b.get(ff + 1)? {
            0x00 | 0xD0..=0xD7 => at = ff + 2,
            0xFF => at = ff + 1,
            _ => return Some(ff),
        }
    }
}

// ---------------------------------------------------------------------------
// PNG.

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// The chunks that make the picture or say how it is shown: the critical
/// ones, transparency, colour and HDR signalling (with the names of the
/// drafts of the mastering and light level chunks), and animation.
const PNG_KEEP: [&[u8; 4]; 20] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"bKGD", b"pHYs", b"cICP", b"mDCV", b"cLLI", b"mDCv", b"cLLi", b"acTL", b"fcTL", b"fdAT",
];

/// CRC-32 of PNG (the polynomial of ISO 3309), bit by bit: it is only ever
/// taken of the one chunk written here.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for &byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The eXIf chunk of the minimal EXIF.
fn exif_chunk(orientation: u16) -> Vec<u8> {
    let tiff = minimal_tiff(orientation);
    let mut chunk = (tiff.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(b"eXIf");
    chunk.extend_from_slice(&tiff);
    chunk.extend_from_slice(&crc32(&[b"eXIf", &tiff]).to_be_bytes());
    chunk
}

fn png(b: &[u8]) -> Option<Cleaned> {
    let mut out = Out::new(b);
    out.keep(0..8);
    let mut exif = Exif::default();
    let mut pixels = false;
    let mut at = 8;
    loop {
        let head = b.get(at..at + 8)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let kind = [head[4], head[5], head[6], head[7]];
        if len > 0x7FFF_FFFF || !kind.iter().all(u8::is_ascii_alphabetic) {
            return None;
        }
        let data = at + 8;
        let end = data
            .checked_add(usize::try_from(len).ok()?)?
            .checked_add(4)?;
        let body = b.get(data..end - 4)?;
        if end > b.len() {
            return None;
        }
        // The header comes first, and only once.
        if (at == 8) != (&kind == b"IHDR") {
            return None;
        }
        match &kind {
            b"IEND" => {
                out.keep(at..end);
                return Some(cleaned(out.finish()));
            }
            // Readers take the orientation from before the pixels only, so
            // an eXIf after them goes with nothing in its place.
            b"eXIf" if !pixels => match exif.step(body.strip_prefix(b"Exif\0\0").unwrap_or(body)) {
                ExifStep::Keep => out.keep(at..end),
                ExifStep::Write(o) => out.put(&exif_chunk(o)),
                ExifStep::Drop => {}
            },
            k if PNG_KEEP.contains(&k) => {
                pixels |= k == b"IDAT";
                out.keep(at..end);
            }
            // A critical chunk not known here may change the picture.
            k if k[0].is_ascii_uppercase() => return None,
            _ => {}
        }
        at = end;
    }
}

// ---------------------------------------------------------------------------
// WebP.

/// The flags of the extended header that say EXIF and XMP are there.
const WEBP_EXIF: u8 = 0x08;
const WEBP_XMP: u8 = 0x04;

/// The chunk at `at` of a RIFF that ends at `end`: its kind, its data and
/// where the next chunk starts (the data is padded to an even length).
fn riff_chunk(b: &[u8], at: usize, end: usize) -> Option<([u8; 4], Range<usize>, usize)> {
    let head = b.get(at..at.checked_add(8)?)?;
    let kind = [head[0], head[1], head[2], head[3]];
    let len = usize::try_from(u32::from_le_bytes([head[4], head[5], head[6], head[7]])).ok()?;
    let data = at + 8;
    let data_end = data.checked_add(len)?;
    let next = data_end.checked_add(len & 1)?;
    (next <= end).then_some((kind, data..data_end, next))
}

/// The EXIF chunk of the minimal EXIF (WebP keeps the TIFF without the
/// "Exif" prefix of JPEG).
fn exif_riff_chunk(orientation: u16) -> Vec<u8> {
    let tiff = minimal_tiff(orientation);
    let mut chunk = b"EXIF".to_vec();
    chunk.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&tiff);
    chunk
}

fn webp(b: &[u8]) -> Option<Cleaned> {
    let size = usize::try_from(u32::from_le_bytes([
        *b.get(4)?,
        *b.get(5)?,
        *b.get(6)?,
        *b.get(7)?,
    ]))
    .ok()?;
    let end = size.checked_add(8)?;
    if end > b.len() {
        return None;
    }
    let mut out = Out::new(b);
    out.keep(0..12);
    let (kind, data, next) = riff_chunk(b, 12, end)?;
    let flags = match &kind {
        // A simple file is its picture alone; whatever follows it goes.
        b"VP8 " | b"VP8L" => {
            out.keep(12..next);
            None
        }
        b"VP8X" if data.len() >= 10 => {
            out.keep(12..next);
            Some(*b.get(data.start)?)
        }
        _ => return None,
    };
    let mut written = false;
    if flags.is_some() {
        let mut exif = Exif::default();
        let mut image = false;
        let mut at = next;
        while at < end {
            let (kind, data, next) = riff_chunk(b, at, end)?;
            match &kind {
                b"ICCP" | b"ANIM" | b"ALPH" => out.keep(at..next),
                b"ANMF" | b"VP8 " | b"VP8L" => {
                    image = true;
                    out.keep(at..next);
                }
                b"EXIF" => {
                    let body = b.get(data)?;
                    match exif.step(body.strip_prefix(b"Exif\0\0").unwrap_or(body)) {
                        ExifStep::Keep => {
                            written = true;
                            out.keep(at..next);
                        }
                        ExifStep::Write(o) => {
                            written = true;
                            out.put(&exif_riff_chunk(o));
                        }
                        ExifStep::Drop => {}
                    }
                }
                // XMP and the chunks not known here.
                _ => {}
            }
            at = next;
        }
        if !image {
            return None;
        }
    }
    let changed = out.finish();
    let new_flags =
        flags.map(|f| (f & !(WEBP_EXIF | WEBP_XMP)) | if written { WEBP_EXIF } else { 0 });
    let mut bytes = match changed {
        None if new_flags == flags => return Some(Cleaned::Clean),
        None => b.to_vec(),
        Some(bytes) => bytes,
    };
    if let Some(f) = new_flags {
        // The extended header is the first chunk, at the same place in
        // the output; its flags are the first byte of its data.
        *bytes.get_mut(20)? = f;
    }
    let riff = u32::try_from(bytes.len() - 8).ok()?;
    bytes.get_mut(4..8)?.copy_from_slice(&riff.to_le_bytes());
    Some(Cleaned::Stripped(bytes))
}

// ---------------------------------------------------------------------------
// GIF.

/// The application extensions a GIF is shown with: looping, and the ICC
/// profile.
const GIF_KEEP: [&[u8; 11]; 3] = [b"NETSCAPE2.0", b"ANIMEXTS1.0", b"ICCRGBG1012"];

/// The size of the colour table a packed field announces.
fn colour_table(packed: u8) -> usize {
    if packed & 0x80 != 0 {
        3 << ((packed & 0x07) + 1)
    } else {
        0
    }
}

/// Where the data sub-blocks that start at `at` end, after their
/// terminator. The XMP extension is not honest sub-blocks, but its magic
/// trailer makes a walk of them land on the terminator all the same.
fn sub_blocks(b: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let size = *b.get(at)?;
        at += 1;
        if size == 0 {
            return Some(at);
        }
        at += usize::from(size);
    }
}

fn gif(b: &[u8]) -> Option<Cleaned> {
    // The header, the logical screen and its colour table.
    let mut at = 13 + colour_table(*b.get(10)?);
    b.get(..at)?;
    let mut out = Out::new(b);
    out.keep(0..at);
    loop {
        match *b.get(at)? {
            0x3B => {
                out.keep(at..at + 1);
                return Some(cleaned(out.finish()));
            }
            0x2C => {
                let code_size = at + 10 + colour_table(*b.get(at + 9)?);
                b.get(code_size)?;
                let end = sub_blocks(b, code_size + 1)?;
                out.keep(at..end);
                at = end;
            }
            0x21 => {
                let label = *b.get(at + 1)?;
                let end = sub_blocks(b, at + 2)?;
                let keep = match label {
                    // Graphic control and plain text, which is drawn.
                    0xF9 | 0x01 => true,
                    0xFF => {
                        b.get(at + 2) == Some(&11)
                            && b.get(at + 3..at + 14)
                                .is_some_and(|id| GIF_KEEP.iter().any(|k| id == &k[..]))
                    }
                    // Comments and extensions not known here.
                    _ => false,
                };
                if keep {
                    out.keep(at..end);
                }
                at = end;
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use messenger_avatar::{decode, photo_jpeg, png_of_rgba, upright_size};

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    fn stripped(bytes: &[u8]) -> Vec<u8> {
        match clean(bytes) {
            Cleaned::Stripped(out) => out,
            other => panic!("expected Stripped, got {other:?}"),
        }
    }

    /// A small xorshift: the same numbers on every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    fn noise_rgba(w: u32, h: u32, seed: u64) -> Vec<u8> {
        let mut rng = Rng(seed);
        (0..w * h)
            .flat_map(|_| [rng.next() as u8, rng.next() as u8, rng.next() as u8, 255])
            .collect()
    }

    /// Both pictures decode to the same pixels, the same way up: the
    /// decoder of the crate hides its pixels, so they are compared as the
    /// deterministic JPEG written of them.
    fn assert_same_pixels(a: &[u8], b: &[u8]) {
        let (da, db) = (decode(a).unwrap(), decode(b).unwrap());
        assert_eq!((da.width(), da.height()), (db.width(), db.height()));
        assert_eq!(photo_jpeg(&da, 4096, 100), photo_jpeg(&db, 4096, 100));
        assert_eq!(upright_size(a), upright_size(b));
    }

    // --- EXIF of a camera, little-endian ---------------------------------

    /// A camera's EXIF: make, orientation, the date of the shot and a GPS
    /// place, in a little-endian TIFF.
    fn camera_tiff(orientation: u16) -> Vec<u8> {
        let mut t = b"II*\0".to_vec();
        t.extend_from_slice(&8u32.to_le_bytes());
        let entry = |t: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: [u8; 4]| {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&kind.to_le_bytes());
            t.extend_from_slice(&count.to_le_bytes());
            t.extend_from_slice(&value);
        };
        let (make, date, datum) = (
            b"SecretCamera\0",
            b"2024:05:17 10:20:30\0",
            b"GPS-SECRET-PLACE\0",
        );
        let (make_at, date_at, datum_at) = (110u32, 123u32, 143u32);
        // IFD0 at 8.
        t.extend_from_slice(&4u16.to_le_bytes());
        entry(&mut t, 0x010F, 2, make.len() as u32, make_at.to_le_bytes());
        let [o0, o1] = orientation.to_le_bytes();
        entry(&mut t, 0x0112, 3, 1, [o0, o1, 0, 0]);
        entry(&mut t, 0x8769, 4, 1, 62u32.to_le_bytes());
        entry(&mut t, 0x8825, 4, 1, 80u32.to_le_bytes());
        t.extend_from_slice(&[0; 4]);
        assert_eq!(t.len(), 62);
        // The EXIF IFD: the date of the shot.
        t.extend_from_slice(&1u16.to_le_bytes());
        entry(&mut t, 0x9003, 2, date.len() as u32, date_at.to_le_bytes());
        t.extend_from_slice(&[0; 4]);
        assert_eq!(t.len(), 80);
        // The GPS IFD.
        t.extend_from_slice(&2u16.to_le_bytes());
        entry(&mut t, 0x0001, 2, 2, *b"N\0\0\0");
        entry(
            &mut t,
            0x0012,
            2,
            datum.len() as u32,
            datum_at.to_le_bytes(),
        );
        t.extend_from_slice(&[0; 4]);
        assert_eq!(t.len(), 110);
        t.extend_from_slice(make);
        t.extend_from_slice(date);
        t.extend_from_slice(datum);
        t
    }

    const SECRETS: [&[u8]; 3] = [b"SecretCamera", b"2024:05:17", b"GPS-SECRET-PLACE"];

    #[test]
    fn the_orientation_is_read_in_either_byte_order() {
        assert_eq!(turned(&camera_tiff(6)), Some(6));
        assert_eq!(turned(&camera_tiff(1)), None);
        assert_eq!(turned(&camera_tiff(9)), None);
        assert_eq!(turned(&minimal_tiff(8)), Some(8));
        assert_eq!(turned(&minimal_tiff(8)[..19]), None);
        assert_eq!(turned(b"II*\0\xff\xff\xff\xff"), None);
    }

    // --- JPEG -------------------------------------------------------------

    fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(body);
        s
    }

    /// A real JPEG of noise, from the encoder of the crate.
    fn jpeg_photo(w: u32, h: u32) -> Vec<u8> {
        let png = png_of_rgba(w, h, &noise_rgba(w, h, 7)).unwrap();
        photo_jpeg(&decode(&png).unwrap(), 4096, 90)
    }

    /// Where the segments after SOI and the JFIF header start.
    fn after_app0(jpeg: &[u8]) -> usize {
        if jpeg[2..4] == [0xFF, 0xE0] {
            4 + usize::from(u16::from_be_bytes([jpeg[4], jpeg[5]]))
        } else {
            2
        }
    }

    /// A photo with everything a camera and an editor leave in it.
    fn loaded_jpeg(src: &[u8], orientation: u16) -> Vec<u8> {
        let at = after_app0(src);
        let exif = segment(
            0xE1,
            &[&b"Exif\0\0"[..], &camera_tiff(orientation)].concat(),
        );
        let xmp = segment(
            0xE1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>XMP-SECRET</x:xmpmeta>",
        );
        let icc = segment(0xE2, b"ICC_PROFILE\0\x01\x01ICC-BYTES-KEPT");
        let mpf = segment(0xE2, b"MPF\0MPF-SECRET");
        let com = segment(0xFE, b"COMMENT-SECRET");
        let iptc = segment(0xED, b"Photoshop 3.0\08BIM\x04\x04IPTC-SECRET");
        [
            &src[..at],
            &exif,
            &xmp,
            &icc,
            &mpf,
            &com,
            &iptc,
            &src[at..],
            b"TRAILER-SECRET",
        ]
        .concat()
    }

    #[test]
    fn a_camera_jpeg_loses_its_metadata_and_keeps_its_picture() {
        let src = jpeg_photo(48, 32);
        assert_eq!(clean(&src), Cleaned::Clean);
        let input = loaded_jpeg(&src, 6);
        assert_eq!(upright_size(&input), Some((32, 48)));
        let out = stripped(&input);

        for secret in SECRETS.iter().chain(&[
            &b"XMP-SECRET"[..],
            b"COMMENT-SECRET",
            b"IPTC-SECRET",
            b"MPF-SECRET",
        ]) {
            assert!(has(&input, secret));
            assert!(!has(&out, secret), "{}", String::from_utf8_lossy(secret));
        }
        assert!(!has(&out, b"TRAILER-SECRET"));
        assert!(!has(&out, b"http://ns.adobe.com/xap"));
        assert!(has(&out, b"ICC_PROFILE\0\x01\x01ICC-BYTES-KEPT"));
        assert!(has(&out, &exif_app1(6)));
        assert!(
            out.ends_with(&src[after_app0(&src)..]),
            "tables, frame and scan untouched"
        );
        assert!(out.len() < input.len());

        assert_same_pixels(&input, &out);
        assert_eq!(upright_size(&out), Some((32, 48)));
        assert_eq!(clean(&out), Cleaned::Clean);
    }

    #[test]
    fn a_jpeg_upright_keeps_no_exif_at_all() {
        let src = jpeg_photo(16, 8);
        let at = after_app0(&src);
        let plain = segment(0xE1, &[&b"Exif\0\0"[..], &minimal_tiff(1)].concat());
        let input = [&src[..at], &plain, &src[at..]].concat();
        assert_eq!(stripped(&input), src);

        // The camera's EXIF of orientation 1 goes whole too, with the rest.
        let out = stripped(&loaded_jpeg(&src, 1));
        let icc = segment(0xE2, b"ICC_PROFILE\0\x01\x01ICC-BYTES-KEPT");
        assert_eq!(out, [&src[..at], &icc, &src[at..]].concat());
    }

    #[test]
    fn only_the_first_exif_of_a_jpeg_counts() {
        let src = jpeg_photo(16, 8);
        let at = after_app0(&src);
        let first = segment(0xE1, &[&b"Exif\0\0"[..], &minimal_tiff(3)].concat());
        let second = segment(0xE1, &[&b"Exif\0\0"[..], &minimal_tiff(6)].concat());
        let input = [&src[..at], &first, &second, &src[at..]].concat();
        assert_eq!(stripped(&input), [&src[..at], &first, &src[at..]].concat());
    }

    #[test]
    fn the_thumbnails_of_jfif_go() {
        let src = jpeg_photo(16, 8);
        let at = after_app0(&src);
        assert_eq!(&src[..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
        let mut thumb = src[6..at].to_vec();
        thumb.truncate(12);
        thumb.extend_from_slice(&[1, 1, 0xAA, 0xBB, 0xCC]);
        let input = [&src[..2], &segment(0xE0, &thumb), &src[at..]].concat();
        let out = stripped(&input);
        assert_eq!(out, [&src[..2], &jfif_app0(&thumb), &src[at..]].concat());
        assert_eq!(clean(&out), Cleaned::Clean);
        let jfxx = segment(0xE0, b"JFXX\0\x13\x01\x01\xAA\xBB\xCC");
        assert_eq!(stripped(&[&src[..at], &jfxx, &src[at..]].concat()), src);
    }

    #[test]
    fn the_adobe_segment_and_the_jfif_header_are_kept() {
        let src = jpeg_photo(16, 8);
        let at = after_app0(&src);
        let adobe = segment(0xEE, b"Adobe\0\x64\0\0\0\0\x01");
        let with = [&src[..at], &adobe, &src[at..]].concat();
        assert_eq!(clean(&with), Cleaned::Clean);
        let com = segment(0xFE, b"note");
        let out = stripped(&[&src[..at], &com, &adobe, &src[at..]].concat());
        assert_eq!(out, with);
        // A header that only looks like one goes.
        let avi = segment(0xE0, b"AVI1\0\0\0\0");
        assert_eq!(stripped(&[&src[..2], &avi, &src[2..]].concat()), src);
    }

    /// A progressive file of two scans made by hand, with restarts, stuffed
    /// zeros and fill bytes in its data.
    fn progressive(between: &[u8]) -> Vec<u8> {
        let mut f = vec![0xFF, 0xD8];
        f.extend(segment(0xE0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
        f.extend(segment(0xDB, &[0; 65]));
        f.extend(segment(0xC2, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]));
        f.extend(segment(0xC4, &[0; 17]));
        f.extend(segment(0xDD, &[0, 1]));
        f.extend(segment(0xDA, &[1, 1, 0, 0, 0x3F, 0]));
        f.extend([
            0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, 0xFF, 0x00, 0xFF, 0xD1, 0x78, 0xFF, 0xFF,
        ]);
        f.extend(between);
        f.extend(segment(0xC4, &[0x10; 17]));
        f.extend(segment(0xDA, &[1, 1, 0, 1, 0x3F, 0x10]));
        f.extend([0xFF, 0x00, 0xFF, 0xD7, 0xAB, 0xFF, 0xD9]);
        f
    }

    #[test]
    fn the_scans_of_a_progressive_jpeg_are_walked_to_its_end() {
        let plain = progressive(&[]);
        assert_eq!(clean(&plain), Cleaned::Clean);
        let com = segment(0xFE, b"between the scans");
        assert_eq!(stripped(&progressive(&com)), plain);
        let mut trailer = plain.clone();
        trailer.extend_from_slice(b"\xFF\xD8\xFF\xE1 a second picture");
        assert_eq!(stripped(&trailer), plain);
    }

    #[test]
    fn a_jpeg_not_followed_to_its_end_is_unknown() {
        let src = jpeg_photo(16, 8);
        assert_eq!(clean(&src[..src.len() - 2]), Cleaned::Unknown);
        assert_eq!(clean(&src[..src.len() / 2]), Cleaned::Unknown);
        assert_eq!(clean(&[0xFF, 0xD8]), Cleaned::Unknown);
        assert_eq!(
            clean(&[0xFF, 0xD8, 0xFF, 0xD9]),
            Cleaned::Unknown,
            "no picture in it"
        );
        assert_eq!(
            clean(&[0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF, 1, 2, 3]),
            Cleaned::Unknown
        );
        assert_eq!(
            clean(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x01, 0xFF, 0xD9]),
            Cleaned::Unknown
        );
        assert_eq!(clean(&[0xFF, 0xD8, 0x00, 0xFF, 0xD9]), Cleaned::Unknown);
        assert_eq!(
            clean(&[0xFF, 0xD8, 0xFF, 0xF7, 0x00, 0x02, 0xFF, 0xD9]),
            Cleaned::Unknown
        );
        assert_eq!(clean(&[0xFF; 64]), Cleaned::Unknown);
    }

    #[test]
    fn what_is_no_picture_is_unknown() {
        assert_eq!(clean(&[]), Cleaned::Unknown);
        assert_eq!(clean(b"hello, world"), Cleaned::Unknown);
        assert_eq!(clean(b"RIFF\0\0\0\0WAVEfmt "), Cleaned::Unknown);
        assert_eq!(clean(b"\x00\x00\x00\x18ftypheic"), Cleaned::Unknown);
    }

    // --- PNG ----------------------------------------------------------------

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(kind);
        c.extend_from_slice(data);
        c.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
        c
    }

    /// A zlib stream of one stored block.
    fn zlib_stored(data: &[u8]) -> Vec<u8> {
        let len = data.len() as u16;
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(data);
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());
        z
    }

    /// The end of IHDR in a PNG.
    const IHDR_END: usize = 8 + 12 + 13;

    #[test]
    fn the_crc_is_that_of_png() {
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(crc32(&[b"IE", b"ND"]), 0xAE42_6082);
    }

    #[test]
    fn a_png_loses_its_text_and_keeps_its_colour() {
        let src = png_of_rgba(5, 3, &noise_rgba(5, 3, 11)).unwrap();
        assert_eq!(clean(&src), Cleaned::Clean);
        let iccp = chunk(
            b"iCCP",
            &[&b"icc\0\0"[..], &zlib_stored(b"ICC-PROFILE-BYTES")].concat(),
        );
        let gama = chunk(b"gAMA", &45455u32.to_be_bytes());
        let text = chunk(b"tEXt", b"Comment\0TEXT-SECRET");
        let itxt = chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0ITXT-SECRET");
        let time = chunk(b"tIME", &[0x07, 0xE8, 5, 17, 10, 20, 30]);
        let exif = chunk(b"eXIf", &camera_tiff(8));
        let private = chunk(b"prVt", b"PRIVATE-SECRET");
        let input = [
            &src[..IHDR_END],
            &text,
            &iccp,
            &itxt,
            &time,
            &exif,
            &gama,
            &private,
            &src[IHDR_END..],
            b"AFTER-IEND-SECRET",
        ]
        .concat();
        assert_eq!(upright_size(&input), Some((3, 5)));
        let out = stripped(&input);

        for secret in SECRETS.iter().chain(&[
            &b"TEXT-SECRET"[..],
            b"ITXT-SECRET",
            b"PRIVATE-SECRET",
            b"AFTER-IEND-SECRET",
            b"tIME",
        ]) {
            assert!(!has(&out, secret), "{}", String::from_utf8_lossy(secret));
        }
        let minimal = exif_chunk(8);
        assert_eq!(
            &minimal[minimal.len() - 4..],
            &crc32(&[&minimal[4..minimal.len() - 4]]).to_be_bytes()
        );
        assert_eq!(
            out,
            [&src[..IHDR_END], &iccp, &minimal, &gama, &src[IHDR_END..]].concat()
        );

        assert_same_pixels(&input, &out);
        assert_eq!(upright_size(&out), Some((3, 5)));
        assert_eq!(clean(&out), Cleaned::Clean);
    }

    #[test]
    fn an_exif_after_the_pixels_of_a_png_goes_without_a_trace() {
        let src = png_of_rgba(2, 2, &noise_rgba(2, 2, 3)).unwrap();
        let iend = src.len() - 12;
        let exif = chunk(b"eXIf", &camera_tiff(6));
        assert_eq!(stripped(&[&src[..iend], &exif, &src[iend..]].concat()), src);
    }

    #[test]
    fn an_animated_png_keeps_its_frames() {
        let src = png_of_rgba(4, 4, &noise_rgba(4, 4, 5)).unwrap();
        let actl = chunk(b"acTL", &[0, 0, 0, 1, 0, 0, 0, 0]);
        let mut fctl = Vec::new();
        for v in [0u32, 4, 4, 0, 0] {
            fctl.extend_from_slice(&v.to_be_bytes());
        }
        fctl.extend_from_slice(&[0, 1, 0, 10, 0, 0]);
        let fctl = chunk(b"fcTL", &fctl);
        let animated = [&src[..IHDR_END], &actl, &fctl, &src[IHDR_END..]].concat();
        assert_eq!(clean(&animated), Cleaned::Clean);
        let text = chunk(b"tEXt", b"Software\0an editor");
        assert_eq!(
            stripped(&[&src[..IHDR_END], &actl, &text, &fctl, &src[IHDR_END..]].concat()),
            animated
        );
        assert_same_pixels(&animated, &src);
    }

    #[test]
    fn a_png_not_followed_to_its_end_is_unknown() {
        let src = png_of_rgba(2, 2, &noise_rgba(2, 2, 3)).unwrap();
        assert_eq!(clean(&src[..src.len() - 1]), Cleaned::Unknown);
        assert_eq!(clean(&src[..8]), Cleaned::Unknown);
        let critical = chunk(b"ABCD", b"what is this");
        assert_eq!(
            clean(&[&src[..IHDR_END], &critical, &src[IHDR_END..]].concat()),
            Cleaned::Unknown
        );
        let mut huge = src.clone();
        huge[IHDR_END..IHDR_END + 4].copy_from_slice(&0x7FFF_FFF0u32.to_be_bytes());
        assert_eq!(clean(&huge), Cleaned::Unknown);
        assert_eq!(
            clean(&[&src[..8], &src[IHDR_END..]].concat()),
            Cleaned::Unknown,
            "no header first"
        );
    }

    // --- WebP ---------------------------------------------------------------

    /// A lossless 6x4 WebP written by the encoder of the image crate.
    const WEBP_6X4: [u8; 162] = [
        0x52, 0x49, 0x46, 0x46, 0x9a, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x4c, 0x8d, 0x00, 0x00, 0x00, 0x2f, 0x05, 0xc0, 0x00, 0x00, 0xcd, 0x55, 0x20, 0x22, 0x02,
        0x1e, 0xc8, 0x26, 0x00, 0x00, 0x00, 0x00, 0x80, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x38, 0x00, 0xc0, 0x03,
        0x91, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0xff, 0x01, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x78, 0x20, 0x12, 0x00, 0x00,
        0x00, 0x00, 0x00, 0xe7, 0x3f, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0x48, 0xe5, 0x3f, 0x02, 0x00,
    ];

    fn riff_chunk_of(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = kind.to_vec();
        c.extend_from_slice(&(data.len() as u32).to_le_bytes());
        c.extend_from_slice(data);
        if data.len() % 2 == 1 {
            c.push(0);
        }
        c
    }

    fn riff(chunks: &[&[u8]]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut f = b"RIFF".to_vec();
        f.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        f.extend_from_slice(b"WEBP");
        f.extend_from_slice(&body);
        f
    }

    /// The extended header of the 6x4 picture.
    fn vp8x(flags: u8) -> Vec<u8> {
        riff_chunk_of(b"VP8X", &[flags, 0, 0, 0, 5, 0, 0, 3, 0, 0])
    }

    /// The picture chunk of the 6x4 picture, with its padding.
    fn vp8l() -> &'static [u8] {
        &WEBP_6X4[12..]
    }

    #[test]
    fn a_simple_webp_is_clean_and_loses_what_follows_it() {
        assert_eq!(clean(&WEBP_6X4), Cleaned::Clean);
        let lossy = riff(&[&riff_chunk_of(
            b"VP8 ",
            &[0x10, 0x02, 0, 0x9d, 0x01, 0x2a, 1, 0, 1, 0],
        )]);
        assert_eq!(clean(&lossy), Cleaned::Clean);
        let exif = riff_chunk_of(b"EXIF", &camera_tiff(1));
        assert_eq!(stripped(&riff(&[vp8l(), &exif])), WEBP_6X4);
        assert_eq!(stripped(&[&WEBP_6X4[..], b"TRAILER"].concat()), WEBP_6X4);
    }

    #[test]
    fn an_extended_webp_loses_exif_and_xmp() {
        let exif = riff_chunk_of(b"EXIF", &[&b"Exif\0\0"[..], &camera_tiff(1)].concat());
        let xmp = riff_chunk_of(b"XMP ", b"<x:xmpmeta>XMP-SECRET</x:xmpmeta>");
        let unknown = riff_chunk_of(b"ABCD", b"secret");
        let input = riff(&[&vp8x(WEBP_EXIF | WEBP_XMP), vp8l(), &exif, &xmp, &unknown]);
        let out = stripped(&input);
        assert_eq!(out, riff(&[&vp8x(0), vp8l()]));
        assert_eq!(
            u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize,
            out.len() - 8
        );
        assert_same_pixels(&input, &out);
        assert_same_pixels(&WEBP_6X4, &out);
        assert_eq!(clean(&out), Cleaned::Clean);

        // A flag with no chunk behind it is put right too.
        assert_eq!(
            stripped(&riff(&[&vp8x(WEBP_XMP | 0x10), vp8l()])),
            riff(&[&vp8x(0x10), vp8l()])
        );
    }

    #[test]
    fn an_extended_webp_keeps_its_orientation() {
        let xmp = riff_chunk_of(b"XMP ", b"<x/>");
        let raw = riff(&[
            &vp8x(WEBP_EXIF | WEBP_XMP),
            vp8l(),
            &riff_chunk_of(b"EXIF", &camera_tiff(6)),
            &xmp,
        ]);
        assert_eq!(upright_size(&raw), Some((4, 6)));
        // Some writers put the "Exif" prefix of JPEG before the TIFF; the
        // decoder of the image crate does not read it so, the output is
        // read by every reader.
        for body in [camera_tiff(6), [&b"Exif\0\0"[..], &camera_tiff(6)].concat()] {
            let exif = riff_chunk_of(b"EXIF", &body);
            let input = riff(&[&vp8x(WEBP_EXIF | WEBP_XMP), vp8l(), &exif, &xmp]);
            let out = stripped(&input);
            assert_eq!(out, riff(&[&vp8x(WEBP_EXIF), vp8l(), &exif_riff_chunk(6)]));
            for secret in SECRETS {
                assert!(!has(&out, secret));
            }
            assert_eq!(upright_size(&out), Some((4, 6)));
            assert_same_pixels(&raw, &out);
            assert_eq!(clean(&out), Cleaned::Clean);
        }
    }

    #[test]
    fn a_webp_not_followed_to_its_end_is_unknown() {
        assert_eq!(clean(&WEBP_6X4[..100]), Cleaned::Unknown);
        assert_eq!(clean(&riff(&[&vp8x(0)])), Cleaned::Unknown, "no picture");
        assert_eq!(
            clean(&riff(&[&riff_chunk_of(b"ALPH", b"ab")])),
            Cleaned::Unknown
        );
        let mut odd = riff(&[&vp8x(0), vp8l()]);
        odd.truncate(odd.len() - 1);
        let size = (odd.len() - 8) as u32;
        odd[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(clean(&odd), Cleaned::Unknown, "a chunk without its padding");
    }

    // --- GIF ----------------------------------------------------------------

    fn gif_head() -> Vec<u8> {
        [
            &b"GIF89a"[..],
            &[1, 0, 1, 0, 0x80, 0, 0],
            &[0xFF, 0xFF, 0xFF, 0, 0, 0],
        ]
        .concat()
    }

    /// A frame of one white pixel, with its graphic control.
    fn gif_frame(delay: u8) -> Vec<u8> {
        [
            &[0x21, 0xF9, 4, 0, delay, 0, 0, 0][..],
            &[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0],
            &[2, 2, 0x44, 0x01, 0],
        ]
        .concat()
    }

    fn netscape() -> Vec<u8> {
        [&[0x21, 0xFF, 11][..], b"NETSCAPE2.0", &[3, 1, 0, 0, 0]].concat()
    }

    /// The XMP extension: the packet as it is, then the magic trailer.
    fn gif_xmp() -> Vec<u8> {
        let mut x = [
            &[0x21, 0xFF, 11][..],
            b"XMP DataXMP",
            b"<x:xmpmeta>GIF-XMP-SECRET \xc3\xa9t\xc3\xa9</x:xmpmeta>",
        ]
        .concat();
        x.push(0x01);
        x.extend((1..=0xFFu8).rev());
        x.extend([0, 0]);
        x
    }

    #[test]
    fn a_gif_loses_its_comments_and_xmp_and_keeps_its_frames() {
        let plain = [gif_head(), gif_frame(10), b";".to_vec()].concat();
        assert_eq!(clean(&plain), Cleaned::Clean);

        let comment = [&[0x21, 0xFE, 18][..], b"GIF-COMMENT-SECRET", &[0]].concat();
        let other = [&[0x21, 0xFF, 11][..], b"FOOBARAPP10", &[2, 1, 2, 0]].concat();
        let (one, two) = (gif_frame(10), gif_frame(20));
        let input = [
            gif_head(),
            netscape(),
            comment,
            gif_xmp(),
            one.clone(),
            other,
            two.clone(),
            b";AFTER".to_vec(),
        ]
        .concat();
        let out = stripped(&input);
        assert_eq!(
            out,
            [gif_head(), netscape(), one, two, b";".to_vec()].concat()
        );
        assert!(!has(&out, b"SECRET"));
        assert_same_pixels(&input, &out);
        assert_eq!(clean(&out), Cleaned::Clean);
    }

    #[test]
    fn a_gif_not_followed_to_its_end_is_unknown() {
        let plain = [gif_head(), gif_frame(10), b";".to_vec()].concat();
        assert_eq!(clean(&plain[..plain.len() - 1]), Cleaned::Unknown);
        assert_eq!(clean(&plain[..12]), Cleaned::Unknown);
        assert_eq!(clean(b"GIF89a"), Cleaned::Unknown);
        let broken = [gif_head(), vec![0x21, 0xFE, 200, b'x'], b";".to_vec()].concat();
        assert_eq!(clean(&broken), Cleaned::Unknown);
        let stray = [gif_head(), vec![0x00], b";".to_vec()].concat();
        assert_eq!(clean(&stray), Cleaned::Unknown);
    }

    // --- Every format, broken at random -------------------------------------

    #[test]
    fn broken_files_never_panic_and_never_strip_twice() {
        let src = jpeg_photo(24, 16);
        let png = png_of_rgba(5, 3, &noise_rgba(5, 3, 11)).unwrap();
        let exif = chunk(b"eXIf", &camera_tiff(8));
        let text = chunk(b"tEXt", b"Comment\0text");
        let xmp = riff_chunk_of(b"XMP ", b"<x/>");
        let webp_exif = riff_chunk_of(b"EXIF", &camera_tiff(6));
        let comment = [&[0x21, 0xFE, 4][..], b"note", &[0]].concat();
        let bases = [
            loaded_jpeg(&src, 6),
            progressive(&segment(0xFE, b"c")),
            [&png[..IHDR_END], &text, &exif, &png[IHDR_END..]].concat(),
            riff(&[&vp8x(WEBP_EXIF | WEBP_XMP), vp8l(), &webp_exif, &xmp]),
            WEBP_6X4.to_vec(),
            [
                gif_head(),
                netscape(),
                comment,
                gif_xmp(),
                gif_frame(10),
                b";".to_vec(),
            ]
            .concat(),
        ];
        let mut rng = Rng(0x5EED_1234_ABCD_9876);
        let (mut strips, mut unknowns) = (0, 0);
        for round in 0..6000 {
            let mut input = bases[round % bases.len()].clone();
            for _ in 0..=rng.below(3) {
                let at = rng.below(input.len());
                match rng.below(5) {
                    0 => input[at] ^= 1 << rng.below(8),
                    1 => input[at] = rng.next() as u8,
                    2 => input.truncate(at),
                    3 => {
                        input[at] = 0xFF;
                        if at + 1 < input.len() {
                            input[at + 1] = 0xFF;
                        }
                    }
                    _ => input.insert(at, rng.next() as u8),
                }
                if input.is_empty() {
                    break;
                }
            }
            match clean(&input) {
                Cleaned::Stripped(out) => {
                    strips += 1;
                    assert!(out.len() <= input.len() + 64, "round {round}");
                    assert!(out.len() >= 12 && out[..2] == input[..2], "round {round}");
                    assert!(
                        !matches!(clean(&out), Cleaned::Stripped(_)),
                        "round {round} strips twice"
                    );
                }
                Cleaned::Unknown => unknowns += 1,
                Cleaned::Clean => {}
            }
        }
        // The loop reaches both sides.
        assert!(
            strips > 500 && unknowns > 500,
            "{strips} stripped, {unknowns} unknown"
        );
    }
}
