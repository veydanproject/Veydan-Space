// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

/// Why an operation of the lock failed. The core turns it into the error of
/// the commands variant by variant, with the same text: the frontend reads
/// the codes and shows some of the texts.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Database error: {0}")]
    Db(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Vault is locked")]
    VaultLocked,
    #[error("Password vault cannot be unlocked with the current lock")]
    VaultMismatch,
    #[error("Could not decrypt this entry")]
    DecryptFailed,
    #[error("Recovery key does not match")]
    RecoveryInvalid,
    /// The operation would delete a value of a secret box that nothing at
    /// hand reads and a key of this device may still open: the key of the
    /// row while it is closed or another lock's, a replaced key that waits
    /// for its secret. Nothing was deleted ([`crate::Lock::reset`]).
    #[error("Secrets kept on this device cannot be read now and would be lost")]
    SecretsUnread,
    /// Too many wrong secrets in a row: the next one is taken in this many
    /// seconds, counted on this device and kept across restarts. The secret
    /// given now was not looked at.
    #[error("Too many wrong attempts; try again in {0} s")]
    Wait(u64),
    /// The key row is not one this build reads: another `crypto_version`,
    /// or key-derivation parameters that do not parse or exceed what this
    /// build allows — a row written by a newer app. Nothing of it can be
    /// judged here, and nothing was touched: the way on is to update the
    /// app ([`crate::Lock::give_up_unread`]).
    #[error("The vault was written by a newer version of the app; update the app")]
    RowUnsupported,
    /// The lock does not open the key of the row, the row has a recovery
    /// key, and what was asked would remove what that key still reads
    /// ([`crate::Lock::give_up_unread`] without its last argument).
    /// Nothing was removed: the recovery key is tried first.
    #[error("The recovery key of the vault reads what would be removed; try it first")]
    RecoveryUnused,
    /// A reset was asked of a vault the lock did not open, and the secret
    /// given opened it: the vault is open now, and nothing was removed
    /// ([`crate::Lock::reset`]).
    #[error("The vault opened with this secret; nothing was removed")]
    VaultOpened,
    /// Words of the lock's own were asked of a row whose recovery is held
    /// by the Recovery Key of the account ([`crate::Lock::recovery_held`]):
    /// the account has one set of words, the Cloud's, and the lock issues
    /// none beside them ([`crate::Lock::recovery_regenerate`]). Nothing
    /// was written.
    #[error("The recovery of this lock is the Recovery Key of the account; the lock issues no words of its own")]
    RecoveryHeld,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// The secret given is not the lock's: `unlock`, `verify` and the
    /// `current` of `set` say so with the texts [`crate::ERR_WRONG`] and
    /// [`crate::ERR_CURRENT`]; this is the one place that knows them.
    pub fn is_wrong_secret(&self) -> bool {
        matches!(self, Self::Other(m) if m == crate::ERR_WRONG || m == crate::ERR_CURRENT)
    }

    /// A wrap was not stored because the key row is of another key now
    /// than when the wrap was prepared ([`crate::Lock::recovery_store_v2`],
    /// [`crate::Lock::recovery_store_wrap_v2`]): the wrap is made anew.
    pub fn is_row_changed(&self) -> bool {
        matches!(self, Self::Other(m) if m == crate::vault::ERR_ROW_CHANGED)
    }

    /// A wrap kept without its words was not stored because it is not a
    /// wrap ([`crate::Lock::recovery_store_wrap_v2`]): the key row is
    /// untouched, and the wrap is made anew.
    pub fn is_wrap_malformed(&self) -> bool {
        matches!(self, Self::Other(m) if m == crate::vault::ERR_WRAP_MALFORMED)
    }

    pub fn db(e: impl std::fmt::Display) -> Self {
        Self::Db(e.to_string())
    }
    pub fn not_found(e: impl std::fmt::Display) -> Self {
        Self::NotFound(e.to_string())
    }
    pub fn other(e: impl std::fmt::Display) -> Self {
        Self::Other(e.to_string())
    }
}
