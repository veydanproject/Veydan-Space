// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The same file sent again goes as a new message of the chunks the
//! servers hold already, not as a second upload: chats, groups and the
//! channels of communities keep what a file became on the servers (its
//! descriptor, by the hash and size of the file) and send it again within
//! one window, the rule of which lives here.

use crate::descriptor::MediaDescriptor;
use std::path::Path;

/// The longest a file stored once goes again as its chunks.
pub const REUSE_SECS: i64 = 7 * 24 * 3600;

/// How long a file stored once goes again as its chunks, by the retention
/// of the account that put it up (mine), days: a server keeps a file that
/// long since it was last downloaded through that server, so a file is
/// there at least that long from its upload, and a new message of it,
/// sent within half of it, keeps half of it at least. A week at most; a
/// week too when the retention is not known (`None`) or has no limit
/// (`Some(0)`).
pub fn reuse_secs(retention_days: Option<u64>) -> i64 {
    match retention_days {
        None | Some(0) => REUSE_SECS,
        Some(days) => (i64::try_from(days).unwrap_or(i64::MAX).saturating_mul(24 * 3600) / 2).min(REUSE_SECS),
    }
}

/// The shortest retention an account may choose, days (the first step the
/// Cloud offers). A file this device fetched lives by the retention of
/// whoever put it up, which it does not know: it is sent again by its
/// chunks only within `reuse_secs` of this, a day and a half.
pub const SHORTEST_RETENTION_DAYS: u64 = 3;

/// The hex SHA-256 of the file at `path`, read a piece at a time. It
/// reads the whole file: called off the async threads.
pub fn file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(hex::encode(h.finalize()))
}

/// What is kept of `d` for the same file sent again: where its chunks
/// are and how they open, nothing of the message it came in. Its words,
/// its album, its preview and the name it was sent under stay with that
/// message alone, and go when it goes; a file sent again takes its own.
pub fn known_form(d: &MediaDescriptor) -> MediaDescriptor {
    MediaDescriptor {
        name: "file".into(),
        caption: None,
        batch: None,
        pos: None,
        dim: None,
        duration_ms: None,
        waveform: None,
        thumb: None,
        ..d.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 24 * 3600;

    /// A file stored once is sent again by its chunks within half of my
    /// retention, a week at most.
    #[test]
    fn the_window_of_reuse_follows_my_retention() {
        assert_eq!(reuse_secs(Some(3)), 3 * DAY / 2, "a day and a half");
        assert_eq!(reuse_secs(Some(7)), 7 * DAY / 2);
        assert_eq!(reuse_secs(Some(14)), 7 * DAY, "the free one");
        assert_eq!(reuse_secs(Some(365)), 7 * DAY);
        assert_eq!(reuse_secs(Some(u64::MAX)), 7 * DAY);
        assert_eq!(reuse_secs(None), 7 * DAY, "not known");
        assert_eq!(reuse_secs(Some(0)), 7 * DAY, "no limit");
        assert_eq!(reuse_secs(Some(SHORTEST_RETENTION_DAYS)), 3 * DAY / 2, "a file fetched");
    }

    #[test]
    fn the_hash_of_a_file_is_that_of_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let bytes: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(file_sha256(&path).as_deref(), Some(crate::crypto::sha256_hex(&bytes).as_str()));
        assert_eq!(file_sha256(&dir.path().join("none")), None);
    }
}
