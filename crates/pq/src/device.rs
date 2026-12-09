// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The secret of the account as a device keeps it (`internal/messenger-wire.md`
//! §2a, «Секрет на устройстве»): the 32 bytes and the generation they belong
//! to, the `gen` of the key record. One form for the secret store of the app
//! (`identity.pq`) and the copy the push handler of a phone gets, so that
//! both read it the same way.
//!
//! ```text
//! stored = 0x01 ‖ generation (u32, big endian) ‖ pqs (32)      37 bytes
//! ```
//!
//! Anything else — another length, another first byte, generation 0 — is
//! [`CorruptError`], which names no byte of what it read.
//!
//! Beside it, the secrets of earlier generations ([`EarlierSecrets`],
//! decision D21 of `internal/pq-plan.md`): what a device keeps of the
//! secrets it replaced, so that what was sealed to their keys and is still
//! on its way opens. At most [`EARLIER_MAX`] of them, each for
//! [`EARLIER_SECS`] from its replacement, the latest first:
//!
//! ```text
//! stored = 0x01 ‖ n (u8, 0..=2) ‖ n × ( generation (u32, big endian)
//!                                      ‖ replaced at (i64, big endian, unix seconds)
//!                                      ‖ pqs (32) )            2 + 44·n bytes
//! ```
//!
//! They open and never seal: nothing is derived from them for a key
//! record, and no wrap is made to their keys.

use zeroize::Zeroizing;

use crate::secret::{AccountSecret, PQS_LEN};

/// The first byte of the stored form.
pub const STORED_VERSION: u8 = 0x01;
/// The length of the stored form: version, generation, secret.
pub const STORED_LEN: usize = 1 + 4 + PQS_LEN;

/// The stored form does not read. Nothing of it is in the error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the stored secret of the account is corrupt")]
pub struct CorruptError;

/// The secret of the account and its generation, as a device holds them.
/// The generation starts at 1 and grows each time the secret is made anew;
/// it is public (the key record carries it), the secret is not: Debug
/// prints the generation alone, and the secret is erased when dropped.
pub struct PqIdentity {
    pub secret: AccountSecret,
    pub generation: u32,
}

impl std::fmt::Debug for PqIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqIdentity")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl PqIdentity {
    /// The 37 bytes of the stored form.
    pub fn to_stored(&self) -> Zeroizing<[u8; STORED_LEN]> {
        let mut out = Zeroizing::new([0u8; STORED_LEN]);
        out[0] = STORED_VERSION;
        out[1..5].copy_from_slice(&self.generation.to_be_bytes());
        out[5..].copy_from_slice(&self.secret.to_bytes()[..]);
        out
    }

    /// Reads the stored form: exactly 37 bytes, the first 0x01, a
    /// generation of at least 1.
    pub fn from_stored(bytes: &[u8]) -> Result<Self, CorruptError> {
        if bytes.len() != STORED_LEN || bytes[0] != STORED_VERSION {
            return Err(CorruptError);
        }
        let mut generation = [0u8; 4];
        generation.copy_from_slice(&bytes[1..5]);
        let generation = u32::from_be_bytes(generation);
        if generation == 0 {
            return Err(CorruptError);
        }
        let mut secret = [0u8; PQS_LEN];
        secret.copy_from_slice(&bytes[5..]);
        // `from_bytes` erases the array it is given.
        Ok(Self {
            secret: AccountSecret::from_bytes(secret),
            generation,
        })
    }

    /// Whether `other` is the very same secret. Every byte is looked at,
    /// whatever the first difference.
    pub fn same_secret(&self, other: &AccountSecret) -> bool {
        let (a, b) = (self.secret.to_bytes(), other.to_bytes());
        a.iter()
            .zip(b.iter())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
    }
}

/// The first byte of the stored form of the earlier secrets.
pub const EARLIER_VERSION: u8 = 0x01;
/// The most earlier secrets a device keeps.
pub const EARLIER_MAX: usize = 2;
/// How long an earlier secret is kept after it was replaced: the term of
/// a wrap that waits (`msg_pq_pending`), four times what a relay keeps.
pub const EARLIER_SECS: i64 = 30 * 86_400;
/// The length of one earlier secret in the stored form.
const EARLIER_ENTRY_LEN: usize = 4 + 8 + PQS_LEN;

/// A secret this device held before the one it holds now.
pub struct Earlier {
    pub identity: PqIdentity,
    /// When it was replaced, unix seconds.
    pub replaced_at: i64,
}

impl std::fmt::Debug for Earlier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Earlier")
            .field("generation", &self.identity.generation)
            .field("replaced_at", &self.replaced_at)
            .finish_non_exhaustive()
    }
}

/// The secrets of earlier generations a device keeps, the latest
/// replaced first. Debug prints generations and times alone; the secrets
/// are erased when dropped.
#[derive(Debug, Default)]
pub struct EarlierSecrets(Vec<Earlier>);

impl EarlierSecrets {
    pub fn entries(&self) -> &[Earlier] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `replaced`, the secret another one took the place of at `now`,
    /// joins the list as its first: a secret kept already (the very same
    /// bytes under the same generation) is not kept twice, those past
    /// their term go ([`Self::prune`]), and of the rest the oldest go
    /// until [`EARLIER_MAX`] are left.
    pub fn keep(&mut self, replaced: PqIdentity, now: i64) {
        self.prune(now);
        self.0
            .retain(|e| !(e.identity.generation == replaced.generation && e.identity.same_secret(&replaced.secret)));
        self.0.insert(
            0,
            Earlier {
                identity: replaced,
                replaced_at: now,
            },
        );
        self.0.truncate(EARLIER_MAX);
    }

    /// Drops the secrets replaced [`EARLIER_SECS`] ago or longer. One
    /// dated after `now` (the clock stood ahead when it was replaced) is
    /// dated `now`, so that its term is not longer than the rule. Whether
    /// anything changed.
    pub fn prune(&mut self, now: i64) -> bool {
        let before = self.0.len();
        self.0.retain(|e| now.saturating_sub(e.replaced_at) < EARLIER_SECS);
        let mut changed = self.0.len() != before;
        for e in &mut self.0 {
            if e.replaced_at > now {
                e.replaced_at = now;
                changed = true;
            }
        }
        changed
    }

    /// The stored form: 2 + 44·n bytes.
    pub fn to_stored(&self) -> Zeroizing<Vec<u8>> {
        let entries = &self.0[..self.0.len().min(EARLIER_MAX)];
        let mut out = Zeroizing::new(Vec::with_capacity(2 + EARLIER_ENTRY_LEN * entries.len()));
        out.push(EARLIER_VERSION);
        out.push(entries.len() as u8);
        for e in entries {
            out.extend_from_slice(&e.identity.generation.to_be_bytes());
            out.extend_from_slice(&e.replaced_at.to_be_bytes());
            out.extend_from_slice(&e.identity.secret.to_bytes()[..]);
        }
        out
    }

    /// Reads the stored form: the first byte 0x01, a count of at most
    /// [`EARLIER_MAX`], exactly that many entries, each of a generation of
    /// at least 1 and a time that is not negative.
    pub fn from_stored(bytes: &[u8]) -> Result<Self, CorruptError> {
        if bytes.len() < 2 || bytes[0] != EARLIER_VERSION {
            return Err(CorruptError);
        }
        let count = bytes[1] as usize;
        if count > EARLIER_MAX || bytes.len() != 2 + EARLIER_ENTRY_LEN * count {
            return Err(CorruptError);
        }
        let mut out = Vec::with_capacity(count);
        for entry in bytes[2..].as_chunks::<EARLIER_ENTRY_LEN>().0 {
            let mut generation = [0u8; 4];
            generation.copy_from_slice(&entry[..4]);
            let generation = u32::from_be_bytes(generation);
            let mut at = [0u8; 8];
            at.copy_from_slice(&entry[4..12]);
            let replaced_at = i64::from_be_bytes(at);
            if generation == 0 || replaced_at < 0 {
                return Err(CorruptError);
            }
            let mut secret = [0u8; PQS_LEN];
            secret.copy_from_slice(&entry[12..]);
            // `from_bytes` erases the array it is given.
            out.push(Earlier {
                identity: PqIdentity {
                    secret: AccountSecret::from_bytes(secret),
                    generation,
                },
                replaced_at,
            });
        }
        Ok(Self(out))
    }
}
