// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

use serde::Serialize;

/// The error of every command. The frontend reads `code` and `message`, so
/// the variants and their serialized form are a contract.
#[derive(Debug, thiserror::Error, Serialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum AppError {
    #[error("Database error: {0}")]
    Db(String),
    #[error("IO error: {0}")]
    Io(String),
    #[error("Browser error: {0}")]
    Browser(String),
    #[error("Proxy error: {0}")]
    Proxy(String),
    #[error("Not found: {0}")]
    NotFound(String),
    /// The conflict the caller resolved no longer matches the stored one.
    #[error("Conflict changed: {0}")]
    ConflictChanged(String),
    #[error("Vault is locked")]
    VaultLocked,
    #[error("Password vault cannot be unlocked with the current lock")]
    VaultMismatch,
    #[error("Could not decrypt this entry")]
    DecryptFailed,
    #[error("Recovery key does not match")]
    RecoveryInvalid,
    /// A value encrypted under the vault key in memory was not written: the
    /// key row is another key's now, and the second try under it failed as
    /// well (`veydan_lock::ERR_KEY_CHANGED`). Saving again goes through.
    #[error("{}", veydan_lock::ERR_KEY_CHANGED)]
    KeyChanged,
    /// Secrets kept on this device cannot be read now and may be read
    /// later: what was asked would have deleted them unread, and nothing
    /// was deleted (a reset of the vault: `veydan_lock::Error::SecretsUnread`;
    /// the removal of the messenger's identity). The way on is to make
    /// them readable: the recovery key of the lock, or the PIN this device
    /// had before (`vault_replaced_keys_open`).
    #[error("Secrets kept on this device cannot be read now and would be lost")]
    SecretsUnread,
    /// Too many wrong secrets of the lock in a row: `message` is the whole
    /// seconds, in decimal, before the next one is looked at
    /// (`veydan_lock::Error::Wait`). The secret given was not checked.
    #[error("Too many wrong attempts; try again in {0} s")]
    LockWait(String),
    /// The key row of the vault was written by a newer app than this one
    /// (`veydan_lock::Error::RowUnsupported`): nothing was judged and
    /// nothing touched. The way on is to update the app.
    #[error("The vault was written by a newer version of the app; update the app")]
    VaultUnsupported,
    /// What was asked would remove what the recovery key of the vault
    /// still reads (`veydan_lock::Error::RecoveryUnused`): nothing was
    /// removed. The recovery key is offered first; the call is made again
    /// with the word that it is not to be had.
    #[error("The recovery key of the vault reads what would be removed; try it first")]
    RecoveryUnused,
    /// A reset was asked of a vault the lock did not open, and the secret
    /// given opened it (`veydan_lock::Error::VaultOpened`): the vault is
    /// open now and nothing was removed. The screen reads the status
    /// again; a reset asked once more is an ordinary one.
    #[error("The vault opened with this secret; nothing was removed")]
    VaultOpened,
    /// Words of the lock's own were asked while its recovery is held by
    /// the Recovery Key of the account (`veydan_lock::Error::RecoveryHeld`):
    /// the account has one set of words, the Cloud's, and they are issued
    /// anew only there. Nothing was written.
    #[error("The recovery of this lock is the Recovery Key of the account; the lock issues no words of its own")]
    RecoveryHeld,
    #[error("{0}")]
    Other(String),
}

/// Standard result type for all Tauri commands.
pub type CmdResult<T> = Result<T, AppError>;

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        Self::Other(e.to_string())
    }
}

/// The lock fails with the codes and texts the commands had before it was a
/// crate of its own.
impl From<veydan_lock::Error> for AppError {
    fn from(e: veydan_lock::Error) -> Self {
        use veydan_lock::Error as Lock;
        match e {
            Lock::Db(m) => Self::Db(m),
            Lock::NotFound(m) => Self::NotFound(m),
            Lock::VaultLocked => Self::VaultLocked,
            Lock::VaultMismatch => Self::VaultMismatch,
            Lock::DecryptFailed => Self::DecryptFailed,
            Lock::RecoveryInvalid => Self::RecoveryInvalid,
            Lock::SecretsUnread => Self::SecretsUnread,
            Lock::Wait(seconds) => Self::LockWait(seconds.to_string()),
            Lock::RowUnsupported => Self::VaultUnsupported,
            Lock::RecoveryUnused => Self::RecoveryUnused,
            Lock::VaultOpened => Self::VaultOpened,
            Lock::RecoveryHeld => Self::RecoveryHeld,
            Lock::Other(m) if m == veydan_lock::ERR_KEY_CHANGED => Self::KeyChanged,
            Lock::Other(m) => Self::Other(m),
        }
    }
}

impl AppError {
    pub fn db(e: impl std::fmt::Display) -> Self {
        Self::Db(e.to_string())
    }
    pub fn io(e: impl std::fmt::Display) -> Self {
        Self::Io(e.to_string())
    }
    pub fn browser(e: impl std::fmt::Display) -> Self {
        Self::Browser(e.to_string())
    }
    pub fn proxy(e: impl std::fmt::Display) -> Self {
        Self::Proxy(e.to_string())
    }
    pub fn not_found(e: impl std::fmt::Display) -> Self {
        Self::NotFound(e.to_string())
    }
    pub fn conflict_changed(e: impl std::fmt::Display) -> Self {
        Self::ConflictChanged(e.to_string())
    }
    pub fn other(e: impl std::fmt::Display) -> Self {
        Self::Other(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What the frontend receives for each variant.
    #[test]
    fn every_variant_serializes_as_the_frontend_reads_it() {
        let cases = [
            (AppError::db("d"), json!({ "code": "db", "message": "d" })),
            (AppError::io("i"), json!({ "code": "io", "message": "i" })),
            (
                AppError::browser("b"),
                json!({ "code": "browser", "message": "b" }),
            ),
            (
                AppError::proxy("p"),
                json!({ "code": "proxy", "message": "p" }),
            ),
            (
                AppError::not_found("n"),
                json!({ "code": "not_found", "message": "n" }),
            ),
            (
                AppError::conflict_changed("c"),
                json!({ "code": "conflict_changed", "message": "c" }),
            ),
            (AppError::VaultLocked, json!({ "code": "vault_locked" })),
            (AppError::VaultMismatch, json!({ "code": "vault_mismatch" })),
            (AppError::DecryptFailed, json!({ "code": "decrypt_failed" })),
            (
                AppError::RecoveryInvalid,
                json!({ "code": "recovery_invalid" }),
            ),
            (AppError::KeyChanged, json!({ "code": "key_changed" })),
            (AppError::SecretsUnread, json!({ "code": "secrets_unread" })),
            (
                AppError::LockWait("30".into()),
                json!({ "code": "lock_wait", "message": "30" }),
            ),
            (
                AppError::VaultUnsupported,
                json!({ "code": "vault_unsupported" }),
            ),
            (
                AppError::RecoveryUnused,
                json!({ "code": "recovery_unused" }),
            ),
            (AppError::VaultOpened, json!({ "code": "vault_opened" })),
            (AppError::RecoveryHeld, json!({ "code": "recovery_held" })),
            (
                AppError::other("o"),
                json!({ "code": "other", "message": "o" }),
            ),
        ];
        for (error, expected) in cases {
            // A variant added to the enum must be added to the list above.
            match error {
                AppError::Db(_)
                | AppError::Io(_)
                | AppError::Browser(_)
                | AppError::Proxy(_)
                | AppError::NotFound(_)
                | AppError::ConflictChanged(_)
                | AppError::VaultLocked
                | AppError::VaultMismatch
                | AppError::DecryptFailed
                | AppError::RecoveryInvalid
                | AppError::KeyChanged
                | AppError::SecretsUnread
                | AppError::LockWait(_)
                | AppError::VaultUnsupported
                | AppError::RecoveryUnused
                | AppError::VaultOpened
                | AppError::RecoveryHeld
                | AppError::Other(_) => {}
            }
            assert_eq!(serde_json::to_value(&error).unwrap(), expected);
        }
    }

    #[test]
    fn foreign_errors_keep_their_codes() {
        let io = std::io::Error::other("disk");
        assert!(matches!(AppError::from(io), AppError::Io(m) if m == "disk"));
        let db = sqlx::Error::RowNotFound;
        assert!(matches!(AppError::from(db), AppError::Db(_)));
        let json = serde_json::from_str::<u8>("x").unwrap_err();
        assert!(matches!(AppError::from(json), AppError::Other(_)));
    }

    #[test]
    fn errors_of_the_lock_keep_their_codes_and_texts() {
        use veydan_lock::Error as Lock;
        let cases = [
            (Lock::db("d"), "db"),
            (Lock::not_found("recovery key"), "not_found"),
            (Lock::VaultLocked, "vault_locked"),
            (Lock::VaultMismatch, "vault_mismatch"),
            (Lock::DecryptFailed, "decrypt_failed"),
            (Lock::RecoveryInvalid, "recovery_invalid"),
            (Lock::other(veydan_lock::ERR_KEY_CHANGED), "key_changed"),
            (Lock::SecretsUnread, "secrets_unread"),
            (Lock::Wait(30), "lock_wait"),
            (Lock::RowUnsupported, "vault_unsupported"),
            (Lock::RecoveryUnused, "recovery_unused"),
            (Lock::VaultOpened, "vault_opened"),
            (Lock::RecoveryHeld, "recovery_held"),
            (Lock::other("Wrong password"), "other"),
        ];
        for (error, code) in cases {
            let text = error.to_string();
            let app = AppError::from(error);
            assert_eq!(app.to_string(), text);
            assert_eq!(serde_json::to_value(&app).unwrap()["code"], code);
        }
        // The wait reaches the screen as whole seconds.
        let wait = serde_json::to_value(AppError::from(Lock::Wait(900))).unwrap();
        assert_eq!(wait["message"], "900");
    }
}
