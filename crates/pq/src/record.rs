// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The content of the key record of a person (the replaceable event of
//! kind 10390, `internal/pq-plan.md` §3): the JSON alone. The event, its
//! signature and the rule about a growing `gen` belong to whoever
//! publishes and reads it.
//!
//! ```text
//! {"v":1,"kem":{"alg":"ml-kem-768","key":"<base64, 1184 bytes>"},"gen":<u32>,"sig":null}
//! ```
//!
//! A reader takes `v` 1 only, the one algorithm, a key of the exact
//! length that passes the check of FIPS 203, and a `gen` that fits 32
//! bits. Fields it does not know are passed by, `sig` among them: it is
//! the place of a signature key, empty today. A field written twice is
//! refused: two readers must not take two different keys from one record.

use serde::{Deserialize, Serialize};

use crate::kem::{KemKeyError, KemPublicKey, ALG};

/// The version of the content.
pub const VERSION: u32 = 1;
/// The longest content read, in bytes. A content of version 1 is about
/// 1650 bytes; what is far longer is not parsed at all.
pub const MAX_CONTENT: usize = 8192;

/// Why a content is no key record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error("a key record of {0} bytes is too long")]
    TooLong(usize),
    /// Not JSON, a field missing, of another type or written twice.
    #[error("the key record is malformed")]
    Malformed,
    #[error("the version {0} of a key record is not known")]
    Version(u64),
    #[error("the algorithm of the key record is not known")]
    Algorithm,
    #[error("the key of the key record: {0}")]
    Key(#[from] KemKeyError),
}

/// What a key record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRecord {
    /// The ML-KEM-768 key hybrid seals are made to.
    pub kem: KemPublicKey,
    /// `gen`: grows when the secret of the account is made anew.
    pub generation: u32,
}

#[derive(Serialize)]
struct Written<'a> {
    v: u32,
    kem: WrittenKem<'a>,
    #[serde(rename = "gen")]
    generation: u32,
    sig: Option<()>,
}

#[derive(Serialize)]
struct WrittenKem<'a> {
    alg: &'a str,
    key: &'a str,
}

#[derive(Deserialize)]
struct Read {
    v: u64,
    kem: ReadKem,
    #[serde(rename = "gen")]
    generation: u32,
}

#[derive(Deserialize)]
struct ReadKem {
    alg: String,
    key: String,
}

impl KeyRecord {
    /// The content, always the same bytes for the same record.
    pub fn to_content(&self) -> String {
        let key = self.kem.to_base64();
        let written = Written {
            v: VERSION,
            kem: WrittenKem {
                alg: ALG,
                key: &key,
            },
            generation: self.generation,
            sig: None,
        };
        match serde_json::to_string(&written) {
            Ok(content) => content,
            Err(_) => unreachable!("numbers and strings always serialize"),
        }
    }

    /// From a content somebody else published.
    pub fn parse(content: &str) -> Result<Self, RecordError> {
        if content.len() > MAX_CONTENT {
            return Err(RecordError::TooLong(content.len()));
        }
        let read: Read = serde_json::from_str(content).map_err(|_| RecordError::Malformed)?;
        if read.v != u64::from(VERSION) {
            return Err(RecordError::Version(read.v));
        }
        if read.kem.alg != ALG {
            return Err(RecordError::Algorithm);
        }
        Ok(Self {
            kem: KemPublicKey::from_base64(&read.kem.key)?,
            generation: read.generation,
        })
    }
}
