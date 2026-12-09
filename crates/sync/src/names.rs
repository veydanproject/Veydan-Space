// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The table of names of a vault that was carried over from another
//! (`names.bin`, internal/cloud-recovery.md 14.3): the name an object had
//! under the keys of an ancestor, and the name it has here. The names of
//! blobs and the ids of the manifests and of the files of large files are
//! keyed by the vault, so a device that moves to the successor needs the
//! table to read what its handlers remember of the vault before. Sealed as
//! the origin is, with an ident of its own; a build that does not know of
//! it neither reads nor removes it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The key of the object, relative to the root of the vault.
pub const NAMES_KEY: &str = "names.bin";
/// The ident of its envelope.
pub(crate) const NAMES_IDENT: &str = "vault/names";
/// The most a table opens to.
pub(crate) const NAMES_MAX: usize = 64 * 1024 * 1024;
/// The version this build writes and reads.
pub const NAMES_VERSION: u32 = 1;

/// What `names.bin` holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Names {
    pub v: u32,
    /// A name under an ancestor (64 hex) → the name here.
    pub names: BTreeMap<String, String>,
}

impl Default for Names {
    fn default() -> Self {
        Names { v: NAMES_VERSION, names: BTreeMap::new() }
    }
}

impl Names {
    /// The name here of what an ancestor called `old`.
    pub fn get(&self, old: &str) -> Option<&str> {
        self.names.get(old).map(String::as_str)
    }

    /// Of a later build than this one.
    pub fn is_newer(&self) -> bool {
        self.v > NAMES_VERSION
    }
}
