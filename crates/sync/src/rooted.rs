// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! A storage under a prefix: a vault that lives in a folder of another
//! storage (internal/cloud-recovery.md 14.3, the catalogue `v2-<P>/` of an
//! account of Veydan Cloud). The engine above it writes the very bytes it
//! writes at a root; only the keys are longer.

use crate::{Result, Storage, SyncError};
use async_trait::async_trait;
use std::sync::Arc;

/// The first characters of the name of a catalogue.
pub const CATALOGUE_PREFIX: &str = "v2-";

/// The name of the catalogue of an id (32 hex characters): `v2-<id>`.
pub fn catalogue_of(id: &str) -> String {
    format!("{CATALOGUE_PREFIX}{id}")
}

/// `inner` seen from the folder `root`.
pub struct Rooted {
    inner: Arc<dyn Storage>,
    /// With the closing `/`.
    prefix: String,
}

impl Rooted {
    /// `root` is one or more segments without a leading or closing `/`.
    pub fn new(inner: Arc<dyn Storage>, root: &str) -> Result<Rooted> {
        let bad = root.is_empty()
            || root.split('/').any(|s| s.is_empty() || s == "." || s == "..")
            || !root.bytes().all(|b| b.is_ascii_graphic() && b != b'\\' && b != b'%');
        if bad {
            return Err(SyncError::Format(format!("{root:?} is no folder of a storage")));
        }
        Ok(Rooted { inner, prefix: format!("{root}/") })
    }

    fn key(&self, key: &str) -> String {
        format!("{}{key}", self.prefix)
    }
}

#[async_trait]
impl Storage for Rooted {
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let all = self.inner.list(&self.key(prefix)).await?;
        Ok(all.into_iter().filter_map(|k| k.strip_prefix(&self.prefix).map(str::to_string)).collect())
    }

    async fn list_dated(&self, prefix: &str) -> Result<Option<Vec<(String, u64)>>> {
        let all = self.inner.list_dated(&self.key(prefix)).await?;
        Ok(all.map(|all| {
            all.into_iter().filter_map(|(k, at)| k.strip_prefix(&self.prefix).map(|k| (k.to_string(), at))).collect()
        }))
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.inner.get(&self.key(key)).await
    }

    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        self.inner.put(&self.key(key), data).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.inner.delete(&self.key(key)).await
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        self.inner.exists(&self.key(key)).await
    }

    async fn put_if_absent(&self, key: &str, data: &[u8]) -> Result<bool> {
        self.inner.put_if_absent(&self.key(key), data).await
    }
}
