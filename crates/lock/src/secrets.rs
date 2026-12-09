// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Named secret boxes: values a module keeps under the vault key on this
//! device only. A value is bound to the name of its box and to its key, is
//! stored in `lock_secrets` and is never synced.

use crate::error::{Error, Result};
use crate::vault::{decrypt_field, encrypt_field, ROW_ID};
use crate::{Lock, SecretKey};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use zeroize::Zeroizing;

/// The field every value of a box is encrypted as.
pub(crate) const FIELD: &str = "secret";

/// A value encrypted with a vault key that is no longer the key of the row
/// was not written ([`SecretBox::put`]).
pub const ERR_KEY_CHANGED: &str =
    "the vault key changed while the value was written; write it again";

/// The start of the text of a [`BoxFailure::Store`] of a read whose value
/// may be under a replaced key of the vault that still waits for its
/// secret — the PIN this device had ([`Lock::open_replaced_keys`]); the
/// number of the keys that wait follows. A store over a box keeps the text,
/// and the screens name the earlier PIN by it, not by this English.
pub const ERR_REPLACED_WAITS: &str =
    "the value may be under a replaced key of the vault that is still closed";

/// What binds a value to its box and key. For the box `messenger` it is what
/// the messenger's secrets were bound to before the boxes existed.
pub(crate) fn aad(name: &str, key: &str) -> String {
    format!("{name}:{key}")
}

/// One box of the lock; `Lock::secret_box` hands it out.
pub struct SecretBox<'a> {
    pub(crate) lock: &'a Lock,
    pub(crate) name: &'a str,
}

impl SecretBox<'_> {
    /// The value under `key`, `None` when there is none. Fails while the vault is closed.
    pub async fn get(&self, key: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let (vault_key, _) = self.lock.require_open()?;
        self.get_under(key, &vault_key).await
    }

    /// [`Self::get`] with the vault key `vault_key`.
    async fn get_under(&self, key: &str, vault_key: &SecretKey) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM lock_secrets WHERE box = ? AND key = ?")
                .bind(self.name)
                .bind(key)
                .fetch_optional(&self.lock.db)
                .await
                .map_err(Error::db)?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let b64 = Zeroizing::new(decrypt_field(
            vault_key,
            &aad(self.name, key),
            FIELD,
            &stored,
        )?);
        let bytes = B64
            .decode(b64.as_bytes())
            .map_err(|_| Error::DecryptFailed)?;
        Ok(Some(Zeroizing::new(bytes)))
    }

    /// Store `value` under `key`. The first value of a device without a key
    /// row makes the row; fails while the vault is closed.
    ///
    /// The value is written only while the key row is the one of the key
    /// it was encrypted with, in the one statement that writes it: a key
    /// taken before a synced row brought another one (this process, or
    /// another over the same data file, moved the values to the new key and
    /// gave the old one up) would leave the value under a key nothing opens
    /// any more. Then the key in memory follows the row and the value is
    /// written once more under the key of the row; when that one does not
    /// open either, nothing is written and the error says to write again.
    pub async fn put(&self, key: &str, value: &[u8]) -> Result<()> {
        let (vault_key, vault_id) = self.lock.ensure_key().await?;
        if self.put_under(key, value, &vault_key, &vault_id).await? {
            return Ok(());
        }
        // Memory was on a key the row no longer has: it follows the row.
        self.lock.refresh_after_sync().await;
        let (vault_key, now) = self.lock.ensure_key().await?;
        if now != vault_id && self.put_under(key, value, &vault_key, &now).await? {
            return Ok(());
        }
        Err(Error::other(ERR_KEY_CHANGED))
    }

    /// One write of [`Self::put`] under the key `vault_id`: false when the
    /// row is not that key's and nothing was written.
    async fn put_under(&self, key: &str, value: &[u8], vault_key: &SecretKey, vault_id: &str) -> Result<bool> {
        let b64 = Zeroizing::new(B64.encode(value));
        let stored = encrypt_field(vault_key, &aad(self.name, key), FIELD, &b64)?;
        let written = sqlx::query(
            "INSERT INTO lock_secrets (box, key, value)
             SELECT ?, ?, ?
             WHERE EXISTS (SELECT 1 FROM password_vault WHERE id = ? AND vault_id = ?)
             ON CONFLICT(box, key) DO UPDATE SET value = excluded.value",
        )
        .bind(self.name)
        .bind(key)
        .bind(stored)
        .bind(ROW_ID)
        .bind(vault_id)
        .execute(&self.lock.db)
        .await
        .map_err(Error::db)?;
        Ok(written.rows_affected() > 0)
    }

    /// Remove the value under `key`. Needs no key, so it works while the vault is closed.
    pub async fn delete(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM lock_secrets WHERE box = ? AND key = ?")
            .bind(self.name)
            .bind(key)
            .execute(&self.lock.db)
            .await
            .map_err(Error::db)?;
        Ok(())
    }

    /// The keys the box holds, sorted. A key is a name, not a secret: it is
    /// stored in the clear beside its value, so this needs no vault key and
    /// works while the vault is closed (the archive of the messenger lists
    /// the keys of groups by it, `internal/platform-spec.md` 9.6).
    pub async fn names(&self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT key FROM lock_secrets WHERE box = ? ORDER BY key")
            .bind(self.name)
            .fetch_all(&self.lock.db)
            .await
            .map_err(Error::db)
    }

    /// Whether `get` and `put` would find the vault key: the vault is open,
    /// or no lock guards it and the key is made on first use.
    pub fn is_unlocked(&self) -> bool {
        self.lock.vault.open_key().is_some() || self.lock.vault.pending().is_some()
    }

    /// [`Self::get`] in the words of a store over a box: the value, or what
    /// its failure says of it — the one place that tells a value no key of
    /// this device will ever open from one that does not open for now.
    ///
    /// `DecryptFailed` is [`BoxFailure::Undecryptable`] only when no
    /// replaced key waits ([`Lock::closed_keys`]) and the replaced keys did
    /// not change while it read. After a synced row brought another vault
    /// key, what the old one encrypted stays under it until the secret that
    /// opens it is named ([`Lock::open_replaced_keys`]); then it is
    /// [`BoxFailure::Store`]. The vault moves such values to the open key
    /// and only after that commit takes the key off the list, which bumps
    /// the generation of the list: a read that saw the old value and a
    /// judgement that saw no key waiting are told apart by it, and the
    /// value is read once more (from this process or another one: the
    /// generation lives in the data file).
    ///
    /// The key the read used must be the one of the key row: a vault key
    /// held from before a synced row brought another one (the share
    /// extension, while the app moved the values; a wrap prepared before
    /// the row came) opens nothing that was moved, and that says nothing of
    /// the value. Then the key in memory follows the row and the value is
    /// read again; a key that still is not the row's is
    /// [`BoxFailure::Store`].
    pub async fn read(&self, key: &str) -> std::result::Result<Option<Zeroizing<Vec<u8>>>, BoxFailure> {
        for _ in 0..2 {
            let before = self
                .lock
                .replaced_generation()
                .await
                .map_err(BoxFailure::of)?;
            let (vault_key, used) = self.lock.require_open().map_err(BoxFailure::of)?;
            match self.get_under(key, &vault_key).await {
                Ok(value) => return Ok(value),
                Err(Error::DecryptFailed) => {
                    #[cfg(test)]
                    self.lock.read_paused().await;
                    match self.judge(before, &used).await? {
                        Verdict::Undecryptable => return Err(BoxFailure::Undecryptable),
                        Verdict::Moved => continue,
                        Verdict::OtherKey => self.lock.refresh_after_sync().await,
                    }
                }
                Err(e) => return Err(BoxFailure::of(e)),
            }
        }
        Err(BoxFailure::Store(
            "the key of the vault or its replaced keys changed while the value was read".into(),
        ))
    }

    /// What a `DecryptFailed` of a read under the vault key `used` (its
    /// id) that began at the generation `before` of the replaced keys says
    /// of the value.
    pub(crate) async fn judge(&self, before: u64, used: &str) -> std::result::Result<Verdict, BoxFailure> {
        let (closed, after, row) = self
            .lock
            .closed_keys_and_generation()
            .await
            .map_err(BoxFailure::of)?;
        if row.as_deref() != Some(used) {
            return Ok(Verdict::OtherKey);
        }
        if closed > 0 {
            return Err(BoxFailure::Store(format!(
                "{ERR_REPLACED_WAITS} ({closed} waiting)"
            )));
        }
        Ok(if after == before {
            Verdict::Undecryptable
        } else {
            Verdict::Moved
        })
    }
}

/// What a read that did not decrypt is, judged after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// No replaced key waits, and none was adopted while it read.
    Undecryptable,
    /// The replaced keys changed while it read: the value may have moved
    /// to the open key; read again.
    Moved,
    /// The key the value was read with is not the key of the row: memory
    /// follows the row, and the value is read again.
    OtherKey,
}

/// What a failure of a box says of the value asked for
/// ([`SecretBox::read`]), for a store over a box to answer in its own
/// words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoxFailure {
    /// The vault is closed, or is another lock's: nothing is read until it opens.
    Locked,
    /// The value is there and no key of this device opens it: the vault
    /// key is open, no replaced key waits, and none was adopted while it
    /// was read. Writing over it loses nothing.
    Undecryptable,
    /// The store failed, or the value may be under a replaced key that is
    /// still closed or was being moved: nothing is said of what it holds.
    Store(String),
}

impl BoxFailure {
    /// An error of the box judged without a read: of `put`, `delete`, or
    /// of the store itself. Never [`Self::Undecryptable`]: only
    /// [`SecretBox::read`] says that.
    pub fn of(e: Error) -> Self {
        match e {
            Error::VaultLocked | Error::VaultMismatch => Self::Locked,
            other => Self::Store(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::testing::pool;
    use crate::testing::PAUSE_READ;
    use crate::{BoxFailure, Error, Event, Lock};
    use std::sync::Arc;

    #[tokio::test]
    async fn a_value_goes_into_its_box_and_comes_back() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        let messenger = lock.secret_box("messenger");
        let other = lock.secret_box("other");

        assert!(messenger.is_unlocked());
        messenger.put("nsec", b"the messenger key").await.unwrap();
        assert_eq!(messenger.get("npub").await.unwrap(), None);
        assert_eq!(
            messenger.get("nsec").await.unwrap().unwrap().as_slice(),
            b"the messenger key"
        );
        assert_eq!(other.get("nsec").await.unwrap(), None);

        // A value moved to another box or key does not open there.
        sqlx::query("UPDATE lock_secrets SET box = 'other'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(other.get("nsec").await.unwrap_err(), Error::DecryptFailed);

        other.delete("nsec").await.unwrap();
        assert_eq!(other.get("nsec").await.unwrap(), None);

        // The names of a box are its own, and readable behind a closed vault.
        messenger.put("group.g.key.k", b"k").await.unwrap();
        messenger.put("b", b"b").await.unwrap();
        lock.lock();
        assert_eq!(messenger.names().await.unwrap(), ["b", "group.g.key.k"]);
        assert!(other.names().await.unwrap().is_empty());
        db.close().await;
    }

    /// After a synced row brought another vault key, a value the replaced
    /// key encrypted does not decrypt while that key waits for its PIN: it
    /// is no undecryptable value but a failure that says nothing
    /// (`Store`), and once the PIN is named it reads again, as it was.
    /// Without a replaced key that waits, a value that does not decrypt is
    /// `Undecryptable`; a closed vault is `Locked`.
    #[tokio::test]
    async fn a_value_under_a_replaced_key_that_waits_is_not_undecryptable() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let messenger = lock.secret_box("messenger");
        messenger.put("identity.pq", b"the secret").await.unwrap();

        // The row of another device, with no lock, takes the place of this
        // one's while the app is locked (the sync keeps the old wrap first).
        lock.lock();
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "theirs", crate::DEFAULT_SECRET).await;
        lock.open_default().await.unwrap();
        assert!(messenger.is_unlocked());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);

        assert_eq!(messenger.get("identity.pq").await.unwrap_err(), Error::DecryptFailed);
        assert!(matches!(
            messenger.read("identity.pq").await,
            Err(BoxFailure::Store(m)) if m.starts_with(crate::ERR_REPLACED_WAITS)
        ));

        assert_eq!(lock.open_replaced_keys("4821").await.unwrap(), 0);
        assert_eq!(
            messenger.get("identity.pq").await.unwrap().unwrap().as_slice(),
            b"the secret"
        );

        // No replaced key waits: a value no key opens is undecryptable.
        sqlx::query("UPDATE lock_secrets SET box = 'other'")
            .execute(&db)
            .await
            .unwrap();
        let other = lock.secret_box("other");
        assert_eq!(other.read("identity.pq").await, Err(BoxFailure::Undecryptable));
        assert_eq!(BoxFailure::of(Error::Db("busy".into())), BoxFailure::Store("Database error: busy".into()));
        assert_eq!(BoxFailure::of(Error::DecryptFailed), BoxFailure::Store("Could not decrypt this entry".into()));
        lock.lock();
        assert_eq!(other.read("identity.pq").await, Err(BoxFailure::Locked));
        db.close().await;
    }

    /// A device whose own key row, behind the PIN 4821, a synced row
    /// without a lock replaced while the app was locked: the value
    /// `identity.pq` stays under the replaced key, which waits for the PIN.
    async fn a_device_whose_key_waits(db: &sqlx::SqlitePool) -> Lock {
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("identity.pq", b"the secret")
            .await
            .unwrap();
        lock.lock();
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(db)
            .await
            .unwrap();
        crate::testing::key_row(db, "theirs", crate::DEFAULT_SECRET).await;
        lock.open_default().await.unwrap();
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        lock
    }

    /// Race B of the review, through `read` itself: the read that did not
    /// decrypt waits before its judgement while the vault moves the value
    /// to the open key and takes the replaced key off the list. No key
    /// waits by then, yet the value reads: the generation of the list
    /// tells it, and the read reads again and gives the value — never
    /// `Undecryptable`.
    #[tokio::test]
    async fn a_value_moved_between_the_read_and_the_judgement_is_read_again() {
        let (db, _dir) = pool().await;
        let lock = Arc::new(a_device_whose_key_waits(&db).await);
        let pause = lock.pause(PAUSE_READ);
        let reader = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.secret_box("messenger").read("identity.pq").await })
        };
        pause.reached.notified().await;
        assert_eq!(lock.open_replaced_keys("4821").await.unwrap(), 0);
        pause.go.notify_one();
        assert_eq!(
            reader.await.unwrap().unwrap().unwrap().as_slice(),
            b"the secret"
        );
        db.close().await;
    }

    /// A read whose replaced keys change while it judges, twice in a row,
    /// says nothing of the value: `Store`, even for a value no key opens.
    #[tokio::test]
    async fn a_read_whose_replaced_keys_change_twice_is_a_failure_of_the_store() {
        let (db, _dir) = pool().await;
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        lock.secret_box("other").put("k", b"v").await.unwrap();
        sqlx::query("UPDATE lock_secrets SET box = 'messenger'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            lock.secret_box("messenger").read("k").await,
            Err(BoxFailure::Undecryptable)
        );

        let pause = lock.pause(PAUSE_READ);
        let reader = {
            let lock = lock.clone();
            tokio::spawn(async move { lock.secret_box("messenger").read("k").await })
        };
        for _ in 0..2 {
            pause.reached.notified().await;
            crate::vault::bump_replaced_gen(&db).await.unwrap();
            pause.go.notify_one();
        }
        assert!(matches!(reader.await.unwrap(), Err(BoxFailure::Store(_))));
        db.close().await;
    }

    /// Review rounds 5 and 6 (finding F1): another lock over the same data
    /// file holds the old vault key while the app takes a synced row with
    /// another key, moves the values to it and gives the old one up. The
    /// stale lock neither reads nor writes under the key the row no longer
    /// has: its memory follows the row, the read gives the moved value and
    /// the write lands under the key of the row — never under a key nothing
    /// opens any more, and never refused for ever.
    #[tokio::test]
    async fn a_read_and_a_write_under_a_key_the_row_no_longer_has_follow_the_row() {
        let (db, _dir) = pool().await;
        crate::testing::key_row(&db, "own", crate::DEFAULT_SECRET).await;
        let stale = Lock::new(db.clone());
        stale.open_default().await.unwrap();
        stale
            .secret_box("messenger")
            .put("identity.pq", b"the secret")
            .await
            .unwrap();

        let app = Lock::new(db.clone());
        app.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "theirs", crate::DEFAULT_SECRET).await;
        app.open_default().await.unwrap();
        assert_eq!(app.closed_keys().await.unwrap(), 0, "moved to the new key");
        assert_eq!(stale.require_open().unwrap().1, "own", "the stale lock is behind");

        assert_eq!(
            stale.secret_box("messenger").read("identity.pq").await.unwrap().unwrap().as_slice(),
            b"the secret"
        );
        assert_eq!(stale.require_open().unwrap().1, "theirs");

        // A write prepared under the old key: refused by the row, written
        // again under the row's key.
        app.keep_replaced_key(Some("third")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "third", crate::DEFAULT_SECRET).await;
        app.open_default().await.unwrap();
        assert_eq!(stale.require_open().unwrap().1, "theirs");
        stale
            .secret_box("messenger")
            .put("identity.pq", b"another")
            .await
            .unwrap();
        assert_eq!(stale.require_open().unwrap().1, "third");
        assert_eq!(
            app.secret_box("messenger").read("identity.pq").await.unwrap().unwrap().as_slice(),
            b"another",
            "written under the key of the row"
        );
        db.close().await;
    }

    /// A write whose key the row does not have, and memory cannot follow
    /// the row (its wrap is another secret's): nothing is written.
    #[tokio::test]
    async fn a_write_whose_key_memory_cannot_follow_writes_nothing() {
        let (db, _dir) = pool().await;
        crate::testing::key_row(&db, "own", crate::DEFAULT_SECRET).await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.secret_box("messenger").put("k", b"v").await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "theirs", "4821").await;

        assert!(lock.secret_box("messenger").put("k", b"w").await.is_err());
        let stored: String = sqlx::query_scalar("SELECT value FROM lock_secrets WHERE key = 'k'")
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(crate::vault::decrypt_field(
            &lock.vault.replaced_key("own").expect("held"),
            &super::aad("messenger", "k"),
            super::FIELD,
            &stored
        )
        .is_ok(), "the value under the old key is as it was");
        db.close().await;
    }

    /// Review round 7, m1: the share extension never migrates the data
    /// file; one the app has not moved to step 4 of the schema yet (no
    /// `lock_state`) still reads its boxes: no table, generation 0.
    #[tokio::test]
    async fn a_data_file_before_step_4_still_reads_its_boxes() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.path().join("app.db").display());
        let db = sqlx::sqlite::SqlitePoolOptions::new().connect(&url).await.unwrap();
        for step in crate::SCHEMA_STEPS[..3].iter() {
            sqlx::query(*step).execute(&db).await.unwrap();
        }
        sqlx::query("CREATE TABLE app_settings (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "own", crate::DEFAULT_SECRET).await;
        let extension = Lock::without_adoption(db.clone());
        extension.open_default().await.unwrap();
        let messenger = extension.secret_box("messenger");
        messenger.put("identity.pq", b"the secret").await.unwrap();
        assert_eq!(messenger.read("identity.pq").await.unwrap().unwrap().as_slice(), b"the secret");
        // A value no key opens is still told apart.
        extension.secret_box("other").put("k", b"v").await.unwrap();
        sqlx::query("UPDATE lock_secrets SET box = 'messenger' WHERE box = 'other'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(messenger.read("k").await, Err(BoxFailure::Undecryptable));
        db.close().await;
    }

    #[tokio::test]
    async fn a_closed_vault_keeps_the_boxes_closed() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let messenger = lock.secret_box("messenger");
        messenger.put("nsec", b"the messenger key").await.unwrap();

        lock.lock();
        assert!(!messenger.is_unlocked());
        assert_eq!(messenger.get("nsec").await.unwrap_err(), Error::VaultLocked);
        assert_eq!(
            messenger.put("nsec", b"another").await.unwrap_err(),
            Error::VaultLocked
        );
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(
            messenger.get("nsec").await.unwrap().unwrap().as_slice(),
            b"the messenger key"
        );
        db.close().await;
    }

    /// A value of a box under `key`, as a put under that key stores it.
    async fn store_under(
        db: &sqlx::Pool<sqlx::Sqlite>,
        key: &crate::SecretKey,
        name: &str,
        value: &str,
    ) {
        use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
        let stored = crate::encrypt_field(
            key,
            &super::aad("messenger", name),
            super::FIELD,
            &B64.encode(value),
        )
        .unwrap();
        sqlx::query("INSERT INTO lock_secrets (box, key, value) VALUES ('messenger', ?, ?)")
            .bind(name)
            .bind(stored)
            .execute(db)
            .await
            .unwrap();
    }

    async fn stored_values(db: &sqlx::Pool<sqlx::Sqlite>) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM lock_secrets")
            .fetch_one(db)
            .await
            .unwrap()
    }

    fn pin(secret: &str) -> crate::LockMeta {
        crate::LockMeta {
            hash: crate::hash_password(secret).unwrap(),
            kind: Some("pin".into()),
            hint: None,
        }
    }

    /// Pq-plan §11, row 131 (a): the PIN of the lock does not open the key
    /// of the row (the state the screen calls a mismatch), and the box of
    /// the messenger holds the key of the account under that key. A reset
    /// would delete it unread — its only copy: it is refused, with its own
    /// error, and nothing is removed, the rows of the caller neither; the
    /// status says so, for the screen not to offer one. The same vault
    /// with empty boxes is reset as before.
    #[tokio::test]
    async fn a_reset_is_refused_while_it_would_delete_a_value_nobody_could_read() {
        let (db, _dir) = pool().await;
        let theirs = crate::testing::key_row(&db, "theirs", "the secret of another lock").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("4821")))
            .await
            .unwrap();
        store_under(&db, &theirs, "nsec", "the messenger key").await;
        store_under(&db, &theirs, "identity.pq", "the post-quantum secret").await;
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, vault_id) VALUES ('pw-1', 'x', 'theirs')",
        )
        .execute(&db)
        .await
        .unwrap();
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        let status = lock.status().await;
        assert_eq!((status.vault.as_str(), status.locked), ("mismatch", false));
        assert!(
            status.secrets_unread,
            "the screen is told not to offer the reset"
        );
        let mut events = lock.subscribe();

        let refused = lock
            .reset("4821", false, |conn| {
                Box::pin(async move {
                    sqlx::query("DELETE FROM passwords")
                        .execute(conn)
                        .await
                        .map(|_| ())
                        .map_err(Error::db)
                })
            })
            .await;
        assert_eq!(refused.unwrap_err(), Error::SecretsUnread);
        assert_eq!(
            crate::key_id(&db).await.unwrap().as_deref(),
            Some("theirs"),
            "the row stays"
        );
        assert_eq!(stored_values(&db).await, 2, "the values stay");
        let passwords: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM passwords")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(passwords, 1, "the caller removed nothing");
        assert!(events.try_recv().is_err());
        let kept: String = sqlx::query_scalar("SELECT value FROM lock_secrets WHERE key = 'nsec'")
            .fetch_one(&db)
            .await
            .unwrap();
        crate::decrypt_field(
            &theirs,
            &super::aad("messenger", "nsec"),
            super::FIELD,
            &kept,
        )
        .expect("the key of the row still opens it");

        // Nothing in the boxes: the reset of a mismatched vault goes through.
        sqlx::query("DELETE FROM lock_secrets")
            .execute(&db)
            .await
            .unwrap();
        assert!(!lock.status().await.secrets_unread);
        lock.reset("4821", false, |_| Box::pin(async { Ok(()) }))
            .await
            .unwrap();
        assert_eq!(events.try_recv().unwrap(), Event::Reset);
        assert_eq!(lock.status().await.vault, "ok");
        assert_ne!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        db.close().await;
    }

    /// Review of pq/lock-rescue, B1 (b), in a mismatch: the lock does not
    /// open the key of the row, the boxes hold values, no recovery key is
    /// at hand — the reset refuses and nothing led out. The person gives
    /// the values up with the word: the boxes are emptied, the key row
    /// stays, and the reset then goes through. With empty boxes there is
    /// nothing to give up.
    #[tokio::test]
    async fn in_a_mismatch_the_word_gives_up_the_boxes_and_the_reset_goes_through() {
        let (db, _dir) = pool().await;
        let theirs = crate::testing::key_row(&db, "theirs", "the secret of another lock").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("4821")))
            .await
            .unwrap();
        store_under(&db, &theirs, "identity.nsec", "the messenger key").await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        let reset = || lock.reset("4821", false, |_| Box::pin(async { Ok(()) }));
        assert_eq!(reset().await.unwrap_err(), Error::SecretsUnread);

        assert_eq!(
            lock.give_up_unread("", Some("4821"), false)
                .await
                .unwrap_err(),
            Error::other(crate::ERR_NOT_CONFIRMED)
        );
        assert_eq!(stored_values(&db).await, 1);
        lock.give_up_unread(crate::GIVE_UP_WORD, Some("4821"), false)
            .await
            .unwrap();
        assert_eq!(stored_values(&db).await, 0);
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        assert!(!lock.status().await.secrets_unread);
        assert_eq!(
            lock.give_up_unread(crate::GIVE_UP_WORD, Some("4821"), false)
                .await
                .unwrap_err(),
            Error::other(crate::ERR_NOTHING_WAITS)
        );
        reset().await.unwrap();
        assert_eq!(lock.status().await.vault, "ok");
        db.close().await;
    }

    /// Review round 3, B1: what a give-up judged by is checked again in
    /// its transaction, in a mismatch too. A row that came while it worked
    /// (sync; the same PIN opens this one) is not the row it judged:
    /// refused, nothing removed.
    #[tokio::test]
    async fn a_give_up_does_not_run_over_a_row_that_came_after_it_judged() {
        let (db, _dir) = pool().await;
        let theirs = crate::testing::key_row(&db, "theirs", "the secret of another lock").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("4821")))
            .await
            .unwrap();
        store_under(&db, &theirs, "identity.nsec", "the messenger key").await;
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");

        let pause = lock.pause(crate::testing::PAUSE_GIVE_UP);
        let giving = {
            let lock = lock.clone();
            tokio::spawn(async move {
                lock.give_up_unread(crate::GIVE_UP_WORD, Some("4821"), false)
                    .await
            })
        };
        pause.reached.notified().await;
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "newer", "4821").await;
        crate::store_lock_meta(&db, "newer", Some(&pin("4821")))
            .await
            .unwrap();
        pause.go.notify_one();

        let refused = giving.await.unwrap().unwrap_err();
        assert_eq!(refused.to_string(), crate::vault::ERR_KEYS_CHANGED);
        assert_eq!(stored_values(&db).await, 1);
        db.close().await;
    }

    /// Row 131 (a), the other stuck state: the vault is open, and a value
    /// stays under a replaced key that waits for the PIN this device had.
    /// The reset is no way out of it (2026-12-09): the lock opens the
    /// vault, so the reset is refused with [`crate::ERR_NOT_MISMATCH`],
    /// before and after that PIN has opened the key and the value has
    /// moved, and nothing goes. The way out is the PIN this device had.
    #[tokio::test]
    async fn an_open_vault_with_a_replaced_key_that_waits_is_not_reset() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        let messenger = lock.secret_box("messenger");
        messenger.put("identity.pq", b"the secret").await.unwrap();
        assert!(!lock.status().await.secrets_unread);

        // The row of another device, behind another PIN, takes its place.
        lock.lock();
        lock.keep_replaced_key(Some("theirs")).await.unwrap();
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        crate::testing::key_row(&db, "theirs", "2222").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("2222")))
            .await
            .unwrap();
        lock.refresh_after_sync().await;
        assert!(lock.unlock("2222").await.unwrap());
        assert_eq!(lock.closed_keys().await.unwrap(), 1);
        messenger
            .put("nsec", b"written under the new key")
            .await
            .unwrap();
        let status = lock.status().await;
        assert_eq!(status.vault, "ok");
        assert!(status.secrets_unread);

        assert_eq!(
            lock.reset("2222", false, |_| Box::pin(async { Ok(()) }))
                .await
                .unwrap_err(),
            Error::other(crate::ERR_NOT_MISMATCH)
        );
        assert_eq!(stored_values(&db).await, 2);
        assert_eq!(lock.closed_keys().await.unwrap(), 1, "the kept wrap stays");
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));

        // The PIN the device had opens the key: the value is read, and the
        // vault is still not reset.
        assert_eq!(lock.open_replaced_keys("4821").await.unwrap(), 0);
        assert_eq!(
            messenger
                .read("identity.pq")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the secret"
        );
        assert!(!lock.status().await.secrets_unread);
        assert_eq!(
            lock.reset("2222", false, |_| Box::pin(async { Ok(()) }))
                .await
                .unwrap_err(),
            Error::other(crate::ERR_NOT_MISMATCH)
        );
        assert_eq!(stored_values(&db).await, 2);
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        db.close().await;
    }

    /// A lock closed in memory whose secret opens the key row is no
    /// mismatch either (2026-12-09): the reset is refused with
    /// [`crate::ERR_NOT_MISMATCH`], the lock stays closed, and nothing
    /// goes — neither the value the key of the row reads nor one no key
    /// of this device will ever open.
    #[tokio::test]
    async fn a_closed_lock_whose_secret_opens_the_row_is_not_reset() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("nsec", b"k")
            .await
            .unwrap();
        store_under(
            &db,
            &crate::SecretKey::random(),
            "orphan",
            "under a key long gone",
        )
        .await;
        let row = crate::key_id(&db).await.unwrap();

        let other = Lock::new(db.clone());
        other.open_default().await.unwrap();
        assert!(other.status().await.locked);
        assert_eq!(
            other
                .reset("4821", false, |_| Box::pin(async { Ok(()) }))
                .await
                .unwrap_err(),
            Error::other(crate::ERR_NOT_MISMATCH)
        );
        assert_eq!(stored_values(&db).await, 2, "nothing goes");
        assert_eq!(crate::key_id(&db).await.unwrap(), row);
        assert!(other.status().await.locked, "and the lock stays closed");
        assert!(other.unlock("4821").await.unwrap());
        assert_eq!(
            other
                .secret_box("messenger")
                .get("nsec")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"k"
        );
        db.close().await;
    }

    /// A synced row that comes between the judgement of a reset and its
    /// transaction may have put values under a key the judgement did not
    /// see: the reset of the mismatch removes nothing, the rows of the
    /// caller neither, and says to try again.
    #[tokio::test]
    async fn a_reset_does_not_run_over_a_row_that_came_after_it_judged_the_boxes() {
        let (db, _dir) = pool().await;
        crate::testing::key_row(&db, "theirs", "the secret of another lock").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("4821")))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, vault_id) VALUES ('pw-1', 'x', 'theirs')",
        )
        .execute(&db)
        .await
        .unwrap();
        let lock = Arc::new(Lock::new(db.clone()));
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");

        let pause = lock.pause(crate::testing::PAUSE_RESET);
        let resetting = {
            let lock = lock.clone();
            tokio::spawn(async move {
                lock.reset("4821", false, |conn| {
                    Box::pin(async move {
                        sqlx::query("DELETE FROM passwords")
                            .execute(conn)
                            .await
                            .map(|_| ())
                            .map_err(Error::db)
                    })
                })
                .await
            })
        };
        pause.reached.notified().await;
        sqlx::query("DELETE FROM password_vault")
            .execute(&db)
            .await
            .unwrap();
        let newer = crate::testing::key_row(&db, "newer", "4821").await;
        crate::store_lock_meta(&db, "newer", Some(&pin("4821")))
            .await
            .unwrap();
        store_under(&db, &newer, "nsec", "the messenger key").await;
        pause.go.notify_one();

        let refused = resetting.await.unwrap().unwrap_err();
        assert_eq!(refused.to_string(), crate::vault::ERR_KEYS_CHANGED);
        assert_eq!(stored_values(&db).await, 1);
        let passwords: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM passwords")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(passwords, 1, "the caller removed nothing");
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("newer"));
        db.close().await;
    }

    /// The guard of 2026-12-09: a reset never empties a vault the lock
    /// opens. With the vault open, the right secret and a caller that
    /// would delete its rows, the reset is refused with
    /// [`crate::ERR_NOT_MISMATCH`]: the key row, every box and every row
    /// of the caller stay, the boxes still read, and no event goes out.
    #[tokio::test]
    async fn a_reset_of_an_open_vault_is_refused_and_removes_nothing() {
        let (db, _dir) = pool().await;
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        lock.set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap();
        lock.secret_box("messenger")
            .put("nsec", b"the messenger key")
            .await
            .unwrap();
        lock.secret_box("other").put("token", b"t").await.unwrap();
        let old_key = crate::key_id(&db).await.unwrap();
        sqlx::query("INSERT INTO passwords (id, password_enc, vault_id) VALUES ('pw-1', 'x', ?)")
            .bind(old_key.as_deref())
            .execute(&db)
            .await
            .unwrap();
        let count = |table: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {table}"
                )))
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        let mut events = lock.subscribe();
        assert_eq!(lock.status().await.vault, "ok");

        let refused = lock
            .reset("4821", false, |conn| {
                Box::pin(async move {
                    sqlx::query("DELETE FROM passwords")
                        .execute(conn)
                        .await
                        .map(|_| ())
                        .map_err(Error::db)
                })
            })
            .await;
        assert_eq!(refused.unwrap_err(), Error::other(crate::ERR_NOT_MISMATCH));
        assert_eq!(crate::key_id(&db).await.unwrap(), old_key);
        assert_eq!(
            (count("passwords").await, count("lock_secrets").await),
            (1, 2)
        );
        assert!(events.try_recv().is_err());
        assert_eq!(lock.status().await.vault, "ok");
        assert_eq!(
            lock.secret_box("messenger")
                .get("nsec")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"the messenger key"
        );
        assert_eq!(
            lock.secret_box("other")
                .get("token")
                .await
                .unwrap()
                .unwrap()
                .as_slice(),
            b"t"
        );
        db.close().await;
    }

    /// The reset of a mismatch: a wrong secret, or a caller whose own
    /// removal fails, removes nothing; the reset itself gives the vault a
    /// new key, the rows of the caller go, the event says so, and the lock
    /// stays and opens the new key.
    #[tokio::test]
    async fn a_reset_of_a_mismatch_replaces_the_key_and_says_so() {
        let (db, _dir) = pool().await;
        crate::testing::key_row(&db, "theirs", "the secret of another lock").await;
        crate::store_lock_meta(&db, "theirs", Some(&pin("4821")))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passwords (id, password_enc, vault_id) VALUES ('pw-1', 'x', 'theirs')",
        )
        .execute(&db)
        .await
        .unwrap();
        let passwords = || {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM passwords")
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let lock = Lock::new(db.clone());
        lock.open_default().await.unwrap();
        assert!(lock.unlock("4821").await.unwrap());
        assert_eq!(lock.status().await.vault, "mismatch");
        let mut events = lock.subscribe();

        // A wrong secret, or a caller whose own removal fails: nothing goes.
        assert!(lock
            .reset("1111", false, |_| Box::pin(async { Ok(()) }))
            .await
            .is_err());
        let failing = lock
            .reset("4821", false, |conn| {
                Box::pin(async move {
                    sqlx::query("DELETE FROM passwords")
                        .execute(&mut *conn)
                        .await
                        .map_err(Error::db)?;
                    Err(Error::other("the caller failed"))
                })
            })
            .await;
        assert_eq!(failing.unwrap_err(), Error::other("the caller failed"));
        assert_eq!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        assert_eq!(passwords().await, 1);
        assert!(events.try_recv().is_err());

        lock.reset("4821", false, |conn| {
            Box::pin(async move {
                sqlx::query("DELETE FROM passwords")
                    .execute(conn)
                    .await
                    .map(|_| ())
                    .map_err(Error::db)
            })
        })
        .await
        .unwrap();

        assert_eq!(events.try_recv().unwrap(), Event::Reset);
        assert_eq!((passwords().await, stored_values(&db).await), (0, 0));
        assert_ne!(crate::key_id(&db).await.unwrap().as_deref(), Some("theirs"));
        assert_eq!(lock.status().await.vault, "ok");
        // The lock stays and opens the new key.
        assert!(lock.enabled().await);
        lock.lock();
        assert!(lock.unlock("4821").await.unwrap());
        lock.secret_box("messenger")
            .put("nsec", b"new")
            .await
            .unwrap();
        db.close().await;
    }
}
