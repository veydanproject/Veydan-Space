// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! What a vault made anew knows of the vault it was carried from, for every
//! device of it (`old.bin`, internal/cloud-recovery.md 14.3, «Кто удаляет
//! старое»): where the old vault lies, its key, the day of its deletion
//! and the book of the carry as the switch left it — so that any device
//! bound to the vault made anew runs the last tail and deletes the old
//! vault on its day when the device that made it is gone (switched to
//! another account, its key removed, the app deleted, the phone lost).
//! Once the old vault is deleted the record says when, and holds no key.
//!
//! Beside it, `old-claim.bin`: which device deletes the old vault now. It
//! is put only where none is ([`crate::storage::Storage::put_if_absent`]),
//! so of two devices at the same moment one deletes and the other stands
//! aside; a claim not renewed within its lease is taken over, and the
//! deletion cut off goes on.
//!
//! Both are sealed as the origin is, each with an ident of its own; a
//! build that does not know of them neither reads nor removes them.

use crate::carry::Book;
use crate::engine::Engine;
use crate::envelope::{self, Kind};
use crate::Result;
use serde::{Deserialize, Serialize};

/// The key of the record, relative to the root of the vault made anew.
pub const OLD_KEY: &str = "old.bin";
/// The ident of its envelope.
pub(crate) const OLD_IDENT: &str = "vault/old";
/// The most a record opens to: the book holds a name per object.
pub(crate) const OLD_MAX: usize = 64 * 1024 * 1024;
/// The version this build writes and reads.
pub const OLD_VERSION: u32 = 1;

/// The key of the claim of the deletion.
pub const CLAIM_KEY: &str = "old-claim.bin";
/// The ident of its envelope.
pub(crate) const CLAIM_IDENT: &str = "vault/old-claim";
/// The most a claim opens to.
const CLAIM_MAX: usize = 4 * 1024;

/// What `old.bin` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Old {
    pub v: u32,
    /// The id of the vault carried from.
    pub vault_id: String,
    /// Where it lies: empty for the root of the storage, else its catalogue.
    #[serde(default)]
    pub root: String,
    /// Its master key, base64; none once it is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// When the root was switched to the vault made anew, unix seconds.
    pub at: u64,
    /// The day of its deletion, unix seconds.
    pub delete_at: u64,
    /// The book of the carry as the switch left it: the last tail of
    /// another device starts from it and carries only what came since.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub book: Option<Book>,
    /// When a device began to delete it, unix seconds, after its check:
    /// a device that takes the deletion over goes on deleting and checks
    /// nothing again in a vault cut short; 0 before.
    #[serde(default)]
    pub deleting_at: u64,
    /// When it was deleted, unix seconds; 0 while it waits.
    #[serde(default)]
    pub deleted_at: u64,
}

impl Old {
    /// Of a later build than this one.
    pub fn is_newer(&self) -> bool {
        self.v > OLD_VERSION
    }

    /// The old vault is gone.
    pub fn deleted(&self) -> bool {
        self.deleted_at > 0
    }

    /// The record once the old vault is deleted: when, and nothing that
    /// opens it.
    pub fn tombstone(&self, at: u64) -> Old {
        Old { key: None, book: None, deleted_at: at, ..self.clone() }
    }
}

/// What `old-claim.bin` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub v: u32,
    /// The device that deletes the old vault.
    pub device: String,
    /// When it took the claim or renewed it, unix seconds.
    pub at: u64,
}

impl Engine {
    /// The record of the vault this one was made from; none in a vault
    /// not made anew, or made anew by a build before it.
    pub async fn read_old(&self) -> Result<Option<Old>> {
        let Some(bytes) = self.storage.get(OLD_KEY).await? else {
            return Ok(None);
        };
        let pt = envelope::open_limited(&self.keys.blob, &self.vault_id, Kind::Blob, OLD_IDENT, &bytes, OLD_MAX)?;
        Ok(Some(serde_json::from_slice(&pt)?))
    }

    /// Writes the record in place of the one there.
    pub async fn write_old(&self, old: &Old) -> Result<()> {
        let bytes = envelope::seal(&self.keys.blob, &self.vault_id, Kind::Blob, OLD_IDENT, &serde_json::to_vec(old)?)?;
        self.storage.put(OLD_KEY, &bytes).await
    }

    /// Who deletes the old vault now, when anyone does.
    pub async fn read_claim(&self) -> Result<Option<Claim>> {
        let Some(bytes) = self.storage.get(CLAIM_KEY).await? else {
            return Ok(None);
        };
        let pt = envelope::open_limited(&self.keys.blob, &self.vault_id, Kind::Blob, CLAIM_IDENT, &bytes, CLAIM_MAX)?;
        Ok(Some(serde_json::from_slice(&pt)?))
    }

    fn sealed_claim(&self, device: &str, now: u64) -> Result<Vec<u8>> {
        let claim = Claim { v: 1, device: device.to_string(), at: now };
        envelope::seal(&self.keys.blob, &self.vault_id, Kind::Blob, CLAIM_IDENT, &serde_json::to_vec(&claim)?)
    }

    /// Takes the deletion of the old vault for `device` at `now`, or
    /// renews the claim it holds; a claim of another device older than
    /// `lease` seconds is taken over (that device was cut off). `true`:
    /// this device deletes; `false`: another one does now.
    pub async fn claim_old(&self, device: &str, now: u64, lease: u64) -> Result<bool> {
        match self.read_claim().await? {
            Some(claim) if claim.device == device => {
                self.storage.put(CLAIM_KEY, &self.sealed_claim(device, now)?).await?;
                return Ok(true);
            }
            Some(claim) if now < claim.at.saturating_add(lease) => return Ok(false),
            Some(_) => self.storage.delete(CLAIM_KEY).await?,
            None => {}
        }
        self.storage.put_if_absent(CLAIM_KEY, &self.sealed_claim(device, now)?).await?;
        // Read back: of two devices that took over a stale claim at once,
        // the one whose claim stands deletes.
        Ok(self.read_claim().await?.is_some_and(|claim| claim.device == device))
    }

    /// Lets the claim of `device` go; another device's stays.
    pub async fn drop_claim(&self, device: &str) -> Result<()> {
        if self.read_claim().await?.is_some_and(|claim| claim.device == device) {
            self.storage.delete(CLAIM_KEY).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::LocalDir;

    async fn engine(dir: &std::path::Path, device: &str) -> (Engine, crate::keys::Vmk) {
        let (engine, vmk) = Engine::create(Box::new(LocalDir::new(dir)), "the passphrase", device).await.unwrap();
        (Engine::with_key(Box::new(LocalDir::new(dir)), &vmk, engine.vault_id(), device), vmk)
    }

    #[tokio::test]
    async fn the_record_is_sealed_and_its_tombstone_holds_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let (engine, _) = engine(dir.path(), "a").await;
        assert_eq!(engine.read_old().await.unwrap(), None);
        let mut book = Book::default();
        book.carried.insert("a".into(), 3);
        let old = Old {
            v: OLD_VERSION,
            vault_id: "o".into(),
            root: String::new(),
            key: Some("a2V5".into()),
            at: 10,
            delete_at: 20,
            book: Some(book),
            deleting_at: 0,
            deleted_at: 0,
        };
        engine.write_old(&old).await.unwrap();
        assert_eq!(engine.read_old().await.unwrap(), Some(old.clone()));
        let bytes = std::fs::read(dir.path().join(OLD_KEY)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("a2V5"), "the key is sealed");
        let gone = old.tombstone(30);
        engine.write_old(&gone).await.unwrap();
        let read = engine.read_old().await.unwrap().unwrap();
        assert!(read.deleted() && read.key.is_none() && read.book.is_none(), "{read:?}");
    }

    #[tokio::test]
    async fn one_device_holds_the_claim_until_its_lease_ends() {
        let dir = tempfile::tempdir().unwrap();
        let (a, vmk) = engine(dir.path(), "a").await;
        let b = Engine::with_key(Box::new(LocalDir::new(dir.path())), &vmk, a.vault_id(), "b");
        assert!(a.claim_old("a", 100, 50).await.unwrap(), "the first takes it");
        assert!(!b.claim_old("b", 120, 50).await.unwrap(), "the second stands aside");
        assert!(a.claim_old("a", 140, 50).await.unwrap(), "the holder renews it");
        assert!(!b.claim_old("b", 180, 50).await.unwrap(), "renewed: still a's");
        assert!(b.claim_old("b", 200, 50).await.unwrap(), "not renewed within the lease: taken over");
        assert!(!a.claim_old("a", 210, 50).await.unwrap(), "the device cut off stands aside");
        a.drop_claim("a").await.unwrap();
        assert_eq!(a.read_claim().await.unwrap().map(|c| c.device), Some("b".into()), "another's claim stays");
        b.drop_claim("b").await.unwrap();
        assert_eq!(a.read_claim().await.unwrap(), None);
    }
}
