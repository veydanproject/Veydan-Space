// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The note a device leaves in its vault of an escrow of the twelve words
//! it wrote (`devices/<id>/escrow/<sha256>.bin`, internal/platform-spec.md
//! 9.8, «Заметка об escrow»): what the object of that sha256 holds, told
//! without its secrets, so that another device with the same words knows
//! it without reading it from the server — each read of an escrow there is
//! a card «someone has your 12 words» on every device of the owner (QA
//! 2026-12-10, R4-1: the move to a vault made anew had every device with
//! the words write its escrow anew, and the second one read the first
//! one's). What the note says is the business of the caller (the module
//! `cloud`); here it is bytes, sealed as the card of a device is (an
//! envelope of the kind of a blob under the key of the blobs) with an
//! ident that names the device and the object, so it cannot be moved to
//! another place. Only the device itself writes under its id, one note at
//! a time. The carry of a vault copies each as it is
//! ([`crate::carry`]). The engines and the collection read nothing of it;
//! a build that does not know of it neither reads nor removes it.

use crate::engine::Engine;
use crate::envelope::{self, Kind};
use crate::{Result, SyncError};

/// The folder of the notes under `devices/<id>/`.
pub const ESCROW_DIR: &str = "escrow";
/// The most a note opens to.
pub const NOTE_MAX: usize = 4 * 1024;

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The key of the note of `device` of the object `sha256` (lowercase hex).
pub fn escrow_note_key(device: &str, sha256: &str) -> String {
    format!("devices/{device}/{ESCROW_DIR}/{sha256}.bin")
}

/// The device and the sha256 a key (relative to a vault) is the note of.
pub fn escrow_note_of(key: &str) -> Option<(&str, &str)> {
    let parts: Vec<&str> = key.split('/').collect();
    match parts.as_slice() {
        ["devices", device, dir, file] if !device.is_empty() && *dir == ESCROW_DIR => {
            let sha256 = file.strip_suffix(".bin")?;
            is_sha256(sha256).then_some((*device, sha256))
        }
        _ => None,
    }
}

pub(crate) fn note_ident(device: &str, sha256: &str) -> String {
    format!("device-escrow/{device}/{sha256}")
}

impl Engine {
    /// Leaves the note of this device of the object `sha256`.
    pub async fn write_escrow_note(&self, sha256: &str, note: &[u8]) -> Result<()> {
        if !is_sha256(sha256) {
            return Err(SyncError::Format(format!("{sha256:?} is no sha256 of an escrow")));
        }
        if note.len() > NOTE_MAX {
            return Err(SyncError::Format(format!("a note of {} bytes is not written", note.len())));
        }
        let sealed =
            envelope::seal(&self.keys.blob, &self.vault_id, Kind::Blob, &note_ident(&self.device_id, sha256), note)?;
        self.storage.put(&escrow_note_key(&self.device_id, sha256), &sealed).await
    }

    /// The note some device of the vault left of the object `sha256`: the
    /// first that opens; none when none does.
    pub async fn read_escrow_note(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        let sha256 = sha256.to_ascii_lowercase();
        if !is_sha256(&sha256) {
            return Ok(None);
        }
        for key in self.storage.list("devices/").await? {
            let Some((device, sha)) = escrow_note_of(&key) else {
                continue;
            };
            if sha != sha256 {
                continue;
            }
            let Some(bytes) = self.storage.get(&key).await? else {
                continue;
            };
            let ident = note_ident(device, sha);
            if let Ok(note) = envelope::open_limited(&self.keys.blob, &self.vault_id, Kind::Blob, &ident, &bytes, NOTE_MAX) {
                return Ok(Some(note));
            }
        }
        Ok(None)
    }

    /// Deletes the notes of this device, but the one of `keep`.
    pub async fn clear_escrow_notes(&self, keep: Option<&str>) -> Result<()> {
        let folder = format!("devices/{}/{ESCROW_DIR}/", self.device_id);
        for key in self.storage.list(&folder).await? {
            let ours = escrow_note_of(&key).is_some_and(|(device, sha)| device == self.device_id && Some(sha) != keep);
            if ours {
                self.storage.delete(&key).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, LocalDir, Storage, Vmk};

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    #[test]
    fn the_key_of_a_note_is_told_from_every_other_object() {
        assert_eq!(escrow_note_of(&escrow_note_key("abc", SHA)), Some(("abc", SHA)));
        for key in [
            "devices/abc/card.bin".to_string(),
            "devices/abc/name.bin".to_string(),
            "devices/abc/log/00000001.bin".to_string(),
            format!("devices/abc/escrow/{}.bin", &SHA[1..]),
            format!("devices/abc/escrow/{}.bin", SHA.to_uppercase()),
            format!("devices//escrow/{SHA}.bin"),
            format!("devices/abc/escrow/{SHA}"),
            format!("devices/abc/other/{SHA}.bin"),
        ] {
            assert_eq!(escrow_note_of(&key), None, "{key}");
        }
    }

    #[tokio::test]
    async fn a_note_is_read_by_any_device_of_the_vault_and_only_there() {
        let dir = tempfile::tempdir().unwrap();
        let (a, vmk) = Engine::create(Box::new(LocalDir::new(dir.path())), "the passphrase", "a").await.unwrap();
        let b = Engine::with_key(Box::new(LocalDir::new(dir.path())), &vmk, a.vault_id(), "b");
        assert_eq!(b.read_escrow_note(SHA).await.unwrap(), None);
        a.write_escrow_note(SHA, b"what stands").await.unwrap();
        assert_eq!(b.read_escrow_note(SHA).await.unwrap().as_deref(), Some(&b"what stands"[..]));
        assert_eq!(b.read_escrow_note(&SHA.to_uppercase()).await.unwrap().as_deref(), Some(&b"what stands"[..]));
        assert_eq!(b.read_escrow_note(OTHER).await.unwrap(), None);
        assert!(a.write_escrow_note("not a sha", b"x").await.is_err());
        // Moved to the place of another object, it opens nowhere.
        let bytes = std::fs::read(dir.path().join(escrow_note_key("a", SHA))).unwrap();
        std::fs::write(dir.path().join(escrow_note_key("a", OTHER)), bytes).unwrap();
        assert_eq!(b.read_escrow_note(OTHER).await.unwrap(), None);
        // Another vault does not open it either.
        let (other, _) = Engine::create(Box::new(LocalDir::new(tempfile::tempdir().unwrap().path())), "another", "c")
            .await
            .unwrap();
        let foreign = Engine::with_key(Box::new(LocalDir::new(dir.path())), &Vmk([3; 32]), other.vault_id(), "c");
        assert_eq!(foreign.read_escrow_note(SHA).await.unwrap(), None);
        // The device keeps one: the others of its own go, those of the
        // other devices stay.
        b.write_escrow_note(OTHER, b"of b").await.unwrap();
        a.write_escrow_note(OTHER, b"of a").await.unwrap();
        a.clear_escrow_notes(Some(OTHER)).await.unwrap();
        let left: Vec<String> = LocalDir::new(dir.path()).list("devices/").await.unwrap();
        let mut notes: Vec<_> = left.iter().filter_map(|k| escrow_note_of(k)).collect();
        notes.sort();
        assert_eq!(notes, [("a", OTHER), ("b", OTHER)]);
        a.clear_escrow_notes(None).await.unwrap();
        assert_eq!(b.read_escrow_note(OTHER).await.unwrap().as_deref(), Some(&b"of b"[..]));
        // The engines read past it.
        let read = b.read_every_log().await.unwrap();
        assert!(read.broken.is_empty(), "{:?}", read.broken);
    }
}
