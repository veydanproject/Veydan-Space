// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Recovery of access to Veydan Cloud (`internal/cloud-recovery.md`): the
//! formats both sides of every scenario have to agree on, and nothing else.
//! The crate knows no relay, no server and no screen.
//!
//! - [`rk`]: the Recovery Key, 128 bits shown as 12 words, and the HKDF
//!   labels every other key is derived from (§3).
//! - [`escrow`]: the escrow the owner's device puts into vstore, sealed
//!   under the key (§4): version 1, and version 2 with the post-quantum
//!   secret of the account.
//! - [`devicelink`]: the inner wrap of the nsec when a new device is linked
//!   with a code of 8 words (§6): version 1, and version 2, which carries
//!   the post-quantum secret to a new device or to one that lacks it alone.
//! - [`pq`]: that secret as the two formats carry it, 32 bytes and a
//!   generation (`internal/pq-plan.md` §3); nothing is derived from it here.
//! - [`gf256`], [`shamir`]: the shares of the key for the trusted people
//!   (§8.2).
//! - [`pow`]: the proof of work of an activation or a recovery request (§9)
//!   and the check code of a request (`services/cloud/spec/recovery.md` §3).
//!
//! Everything secret the crate holds is zeroized when dropped, and what it
//! hands out by value says so at the function (`Share::to_bytes`,
//! `RecoveryKey::from_bytes`); the Debug output of a key names its type
//! and nothing else.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod cbor;
pub mod devicelink;
pub mod escrow;
pub mod gf256;
pub mod kdf;
pub mod pow;
pub mod pq;
pub mod rk;
pub mod shamir;
#[cfg(test)]
mod v2_tests;

pub use escrow::{Escrow, EscrowError, EscrowV2, LockKey, RecoveryParams, Storage, SyncKeys};
pub use kdf::{KdfError, KdfParams};
pub use pow::{Challenge, PowError, Purpose};
pub use pq::PqSecret;
pub use rk::{AuthKey, Label, RecoveryKey, RkError};
pub use shamir::{Recovered, ShamirError, Share, ShareError};
