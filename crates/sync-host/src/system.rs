// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! The system entities every product syncs, over the tables of the core and
//! of the lock: the key row of the lock, the labels of the entity directory,
//! and the settings shared between devices with the keys of the core.

use crate::registry::{Deletion, Hooks, Registry, TableSpec, Upsert};
use crate::Host;
use serde_json::Value;
use sqlx::{Pool, Sqlite};
use veydan_core::{settings, AppError, BoxFuture, CmdResult, Core};
use veydan_lock::Lock;

pub const SETTING_ENTITY: &str = "setting";
/// The row that holds the wrapped key of the password vault and the lock.
pub const VAULT_KEY_ENTITY: &str = veydan_lock::SYNC_TABLE.entity;
/// The name of an entity for a product without its owner (spec 10.2). New in
/// 5.x: 4.0.7 skips the type, and it keeps no blob.
pub const LABEL_ENTITY: &str = "label";

/// Minutes before the lock closes; a setting of the core, read by the shell.
#[cfg(desktop)]
const LOCK_TIMEOUT_KEY: &str = "notes_lock_timeout_min";

pub(crate) fn register(reg: &mut Registry) {
    let vault = veydan_lock::SYNC_TABLE;
    reg.table(
        TableSpec {
            pk: vault.pk,
            ..TableSpec::plain(vault.entity, vault.table, vault.columns)
        },
        Hooks {
            publish_new: Some(key_row_publish_new),
            // Who holds the recovery is this device's word about the
            // account, told by the module `cloud` at any time — offline,
            // before a pull: it never carries a stale row over a newer
            // one (review of pq/fork, round 2, 1).
            quiet: Some("recovery_holder"),
            before_upsert: Some(keep_replaced_key),
            on_delete: Some(keep_key_of_deleted_row),
            // The key in memory follows the row as soon as it is written: a
            // later step of the cycle that fails must not leave the lock on
            // a key the row no longer has (every write of a box would be
            // refused until the next start). What the replaced key
            // encrypted moves once the batch is in: an entry later in the
            // same batch may still come under it (review round 11, 2.1).
            after_write: Some(key_row_written),
            after_apply: Some(key_row_changed),
            ..Hooks::default()
        },
    );
    // Every product takes the labels; only the owners of their kinds write
    // them, through the entity directory.
    reg.table(
        TableSpec {
            pk: "key",
            ..TableSpec::plain(
                LABEL_ENTITY,
                veydan_core::LABELS_TABLE,
                veydan_core::LABEL_COLUMNS,
            )
        },
        Hooks {
            before_upsert: Some(label_of_its_key),
            ..Hooks::default()
        },
    );
    // User preferences shared across desktops; paths, credentials and sync
    // state stay local. The lock hash rides inside `password_vault`, next to
    // the wrap it belongs to. A key no module registered is neither published
    // nor taken, such as the lock keys a dev build once pushed as settings.
    // The language and the timeout of the lock are the device's: another
    // account on it keeps them (`Registry::device_setting`, 9.9).
    #[cfg(desktop)]
    {
        reg.table(
            TableSpec {
                pk: "key",
                ..TableSpec::plain(SETTING_ENTITY, "app_settings", &["value"])
            },
            Hooks::default(),
        );
        reg.device_setting("ui_locale");
        reg.device_setting(LOCK_TIMEOUT_KEY);
    }
}

/// A key row made since a join that left the vault unread waits for
/// `join::settle_join_key` to compare it with the vault's.
fn key_row_publish_new<'a>(db: &'a Pool<Sqlite>, _row: &'a Value) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        settings::get(db, crate::config::JOIN_PENDING)
            .await
            .is_none()
    })
}

/// A label names the entity its key names, whatever the payload says: the
/// directory finds it by the key, a list by the kind. A label always has a
/// name, if an empty one.
fn label_of_its_key<'a>(cx: &'a mut Upsert<'_>) -> BoxFuture<'a, CmdResult<()>> {
    Box::pin(async move {
        let (kind, id) = cx.id.split_once(':').unwrap_or((cx.id, ""));
        cx.payload.insert("kind".into(), Value::String(kind.into()));
        cx.payload.insert("id".into(), Value::String(id.into()));
        if !cx.payload.get("name").is_some_and(Value::is_string) {
            cx.payload
                .insert("name".into(), Value::String(String::new()));
        }
        Ok(())
    })
}

/// A row with another key takes the place of the local one: what this
/// device encrypted with its key must stay readable. A row without the
/// column `recovery_version` gets it by the rule of [`recovery_version_of`].
fn keep_replaced_key<'a>(cx: &'a mut Upsert<'_>) -> BoxFuture<'a, CmdResult<()>> {
    Box::pin(async move {
        let incoming = cx.payload.get("vault_id").and_then(Value::as_str);
        lock(&cx.host)?.keep_replaced_key(incoming).await?;
        if !cx.payload.contains_key(RECOVERY_VERSION) {
            // The lock reads its row: the local second wrap the incoming one is compared with.
            let local = veydan_lock::recovery_wrap(cx.db).await?;
            if let Some(version) = recovery_version_of(local.as_ref(), cx.payload) {
                cx.payload.insert(RECOVERY_VERSION.into(), version);
            }
        }
        Ok(())
    })
}

/// The column of the key row that says what its second wrap is made from.
const RECOVERY_VERSION: &str = "recovery_version";
/// The version a row without the column can only have: a code of 24 chars.
const RECOVERY_VERSION_CODE: i64 = 1;

/// The version a key row without the column `recovery_version` is applied
/// with (platform-spec 8.1): the sender is 4.0.7 or 5.x before C3. While
/// `recovery_salt` and `recovery_wrapped_key` are the local row's, the row
/// keeps its own version (`None`: nothing to write, the column is not in the
/// payload); when either changed, the wrap was written by a client that
/// knows a code alone, and the version is 1.
pub fn recovery_version_of(
    local: Option<&(Option<String>, Option<String>)>,
    incoming: &serde_json::Map<String, Value>,
) -> Option<Value> {
    let (local_salt, local_wrap) = local?;
    let same = |column: &str, mine: &Option<String>| match incoming.get(column) {
        // A column the sender left out keeps its local value: unchanged.
        None => true,
        Some(theirs) => theirs.as_str() == mine.as_deref(),
    };
    if same("recovery_salt", local_salt) && same("recovery_wrapped_key", local_wrap) {
        return None;
    }
    Some(Value::from(RECOVERY_VERSION_CODE))
}

fn keep_key_of_deleted_row<'a>(
    host: &'a Host<'a>,
    _core: &'a Core,
    _id: &'a str,
) -> BoxFuture<'a, CmdResult<Deletion>> {
    Box::pin(async move {
        lock(host)?.keep_replaced_key(None).await?;
        Ok(Deletion::Plain)
    })
}

/// The lock decides which key to keep: only it knows what each module keeps
/// under the key.
pub(crate) fn lock<'a>(host: &Host<'a>) -> CmdResult<&'a Lock> {
    host.state::<Lock>()
        .ok_or_else(|| AppError::other("the lock is not in place"))
}

/// The key row came from another device.
fn key_row_changed<'a>(host: &'a Host<'a>) -> BoxFuture<'a, ()> {
    Box::pin(crate::join::key_row_changed(host))
}

fn key_row_written<'a>(host: &'a Host<'a>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if let Some(lock) = host.state::<Lock>() {
            lock.follow_synced_row().await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Plan, Step};
    use crate::rows::{put_row, read_row};
    use serde_json::{json, Map};
    use std::any::{Any, TypeId};
    use std::collections::HashMap;
    use veydan_core::{db, Directory, Schema};

    const LOCK: Schema = Schema {
        module: "lock",
        steps: veydan_lock::SCHEMA_STEPS,
    };
    const ROWS: &[&str] = &["password_vault", "setting", "label"];
    const PLAN: Plan = Plan {
        collect: &[Step::rows("rows", None, "app", ROWS)],
        apply: &[Step::rows("rows", None, "app", ROWS)],
        late: &[],
    };

    /// The lock of a device, where the hook of the key row finds it.
    struct Locked(Lock);

    impl crate::States for Locked {
        fn state(&self, ty: TypeId) -> Option<&(dyn Any + Send + Sync)> {
            (ty == TypeId::of::<Lock>()).then_some(&self.0 as _)
        }
    }

    async fn device() -> (Core, Locked, tempfile::TempDir) {
        device_with(&[veydan_core::SCHEMA, crate::SCHEMA, LOCK]).await
    }

    async fn device_with(schemas: &[Schema]) -> (Core, Locked, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(&dir.path().join(db::DB_FILE), schemas)
            .await
            .unwrap();
        let lock = Lock::new(pool.clone());
        lock.open_default().await.unwrap();
        (
            Core::new(pool, dir.path().to_owned(), Directory::default()),
            Locked(lock),
            dir,
        )
    }

    fn registry() -> Registry {
        Registry::new().finish(&PLAN).unwrap()
    }

    async fn key_row(core: &Core, registry: &Registry) -> Map<String, Value> {
        let table = registry.table_of(VAULT_KEY_ENTITY).unwrap();
        read_row(&core.db, table, veydan_lock::ROW_ID)
            .await
            .unwrap()
            .and_then(|v| v.as_object().cloned())
            .expect("a key row")
    }

    async fn put(core: &Core, locked: &Locked, registry: &Registry, payload: Map<String, Value>) {
        let table = registry.table_of(VAULT_KEY_ENTITY).unwrap();
        put_row(
            &Host::States(locked),
            &core.db,
            &core.app_data_dir,
            table,
            veydan_lock::ROW_ID,
            payload,
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        locked.0.refresh_after_sync().await;
    }

    /// Review round 6, F1: the key in memory follows the key row as soon
    /// as the row is written, not at the end of the cycle (which a later
    /// step that fails never reaches): a box is written under the key of
    /// the row at once. What the replaced key encrypted moves at the end of
    /// the batch (`after_apply`; review round 11, 2.1).
    #[tokio::test]
    async fn the_lock_follows_the_key_row_as_soon_as_it_is_written() {
        let registry = registry();
        let (a, lock_a, _dir_a) = device().await;
        let (b, lock_b, _dir_b) = device().await;
        lock_a.0.secret_box("messenger").put("k", b"of a").await.unwrap();
        lock_b.0.secret_box("messenger").put("k", b"of b").await.unwrap();
        let (_, theirs) = lock_a.0.require_open().unwrap();
        assert_ne!(lock_b.0.require_open().unwrap().1, theirs);

        let table = registry.table_of(VAULT_KEY_ENTITY).unwrap();
        put_row(
            &Host::States(&lock_b),
            &b.db,
            &b.app_data_dir,
            table,
            veydan_lock::ROW_ID,
            key_row(&a, &registry).await,
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(lock_b.0.require_open().unwrap().1, theirs);
        lock_b.0.secret_box("messenger").put("n", b"new").await.unwrap();
        assert_eq!(
            lock_b.0.secret_box("messenger").read("n").await.unwrap().unwrap().as_slice(),
            b"new",
            "written under the key of the row at once"
        );

        // The end of the batch: what the replaced key encrypted moves.
        let host = Host::States(&lock_b);
        let mut outcome = crate::rows::ApplyOutcome::default();
        outcome.changed.insert(VAULT_KEY_ENTITY.into());
        crate::rows::finish_apply(&host, &b, &[table], &outcome).await;
        assert_eq!(
            lock_b.0.secret_box("messenger").read("k").await.unwrap().unwrap().as_slice(),
            b"of b",
            "moved to the key of the row"
        );
        a.db.close().await;
        b.db.close().await;
    }

    /// A module that keeps passwords under the vault key, as pass does.
    const PW: Schema = Schema {
        module: "pw",
        steps: &["CREATE TABLE passwords (
            id           TEXT PRIMARY KEY NOT NULL,
            password_enc TEXT NOT NULL,
            note_enc     TEXT,
            vault_id     TEXT NOT NULL
        )"],
    };
    const PW_ROWS: &[&str] = &["password_vault", "setting", "label", "password"];
    const PW_PLAN: Plan = Plan {
        collect: &[Step::rows("rows", None, "app", PW_ROWS)],
        apply: &[Step::rows("rows", None, "app", PW_ROWS)],
        late: &[],
    };
    const PW_USER: veydan_lock::KeyUser = veydan_lock::KeyUser {
        holds: |conn, vault_id| {
            Box::pin(async move {
                let held: Option<i64> = sqlx::query_scalar("SELECT 1 FROM passwords WHERE vault_id = ? LIMIT 1")
                    .bind(vault_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(veydan_lock::Error::db)?;
                Ok(held.is_some())
            })
        },
        rekey: |conn, rekey| {
            Box::pin(async move {
                let rows: Vec<(String, String)> =
                    sqlx::query_as("SELECT id, password_enc FROM passwords WHERE vault_id = ?")
                        .bind(rekey.from_id)
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(veydan_lock::Error::db)?;
                let mut complete = true;
                for (id, enc) in rows {
                    let Ok(plain) = veydan_lock::decrypt_field(rekey.from, &id, "password", &enc) else {
                        complete = false;
                        continue;
                    };
                    let moved = veydan_lock::encrypt_field(rekey.to, &id, "password", &plain)?;
                    sqlx::query("UPDATE passwords SET password_enc = ?, vault_id = ? WHERE id = ?")
                        .bind(moved)
                        .bind(rekey.to_id)
                        .bind(&id)
                        .execute(&mut *conn)
                        .await
                        .map_err(veydan_lock::Error::db)?;
                }
                Ok(complete)
            })
        },
    };

    fn pw_tables(reg: &mut Registry) {
        reg.table(
            TableSpec::plain("password", "passwords", &["password_enc", "note_enc", "vault_id"]),
            Hooks::default(),
        );
    }

    async fn pw_device() -> (Core, Locked, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::open(
            &dir.path().join(db::DB_FILE),
            &[veydan_core::SCHEMA, crate::SCHEMA, LOCK, PW],
        )
        .await
        .unwrap();
        let lock = Lock::with_key_users(pool.clone(), vec![PW_USER]);
        lock.open_default().await.unwrap();
        lock.ensure_key().await.unwrap();
        (
            Core::new(pool, dir.path().to_owned(), Directory::default()),
            Locked(lock),
            dir,
        )
    }

    fn op(entity: &str, id: &str, wall_ms: u64, payload: Map<String, Value>) -> veydan_sync::Op {
        veydan_sync::Op {
            entity_type: entity.into(),
            entity_id: id.into(),
            hlc: veydan_sync::Hlc {
                wall_ms,
                counter: 0,
                device_id: "peer".into(),
            },
            deleted: false,
            payload: Value::Object(payload),
        }
    }

    /// Review round 11, 2.1: one batch brings a new key row and, after it,
    /// an entry another device wrote under the key the row replaces. The
    /// adoption runs once the batch is in (`after_apply`), as before the
    /// key row followed at once: run right after the key row, it moved
    /// nothing, dropped the old key, and the entry landed under a key no
    /// row has — «Could not decrypt» here for good.
    #[tokio::test]
    async fn an_entry_under_the_old_key_later_in_the_batch_of_a_new_key_row_still_opens() {
        let mut reg = Registry::new();
        reg.add("pw", pw_tables);
        let registry = reg.finish(&PW_PLAN).unwrap();
        let (a, lock_a, _dir_a) = pw_device().await;
        let (b, lock_b, _dir_b) = pw_device().await;
        let (new_key, new_id) = lock_a.0.require_open().unwrap();
        let (old_key, old_id) = lock_b.0.require_open().unwrap();
        assert_ne!(new_id, old_id);

        // A third device, still on the old key, saved an entry.
        let mut entry = Map::new();
        entry.insert(
            "password_enc".into(),
            json!(veydan_lock::encrypt_field(&old_key, "pw-1", "password", "hunter2").unwrap()),
        );
        entry.insert("note_enc".into(), Value::Null);
        entry.insert("vault_id".into(), json!(old_id));
        let ops = [
            op(VAULT_KEY_ENTITY, veydan_lock::ROW_ID, 2000, key_row(&a, &registry).await),
            op("password", "pw-1", 2001, entry),
        ];
        let host = Host::States(&lock_b);
        let tables = registry.rows(PW_ROWS);
        let outcome = crate::rows::apply_ops(&host, &b, &tables, &ops).await.unwrap();
        crate::rows::finish_apply(&host, &b, &tables, &outcome).await;

        assert_eq!(lock_b.0.require_open().unwrap().1, new_id, "the lock follows the row");
        let (enc, under): (String, String) =
            sqlx::query_as("SELECT password_enc, vault_id FROM passwords WHERE id = 'pw-1'")
                .fetch_one(&b.db)
                .await
                .unwrap();
        assert_eq!(under, new_id, "moved to the key of the row");
        assert_eq!(
            veydan_lock::decrypt_field(&new_key, "pw-1", "password", &enc).unwrap(),
            "hunter2"
        );
        a.db.close().await;
        b.db.close().await;
    }

    /// Review round 7, m2: a row that says nothing about the lock gets
    /// the lock of the session when the lock follows it (`after_write`).
    /// That write is this device's: the state of sync keeps the hash of the
    /// row as it came, so the next collect publishes the lock it now names.
    #[tokio::test]
    async fn the_lock_written_into_a_row_that_named_none_is_published() {
        use crate::rows::{payload_hash, Put};
        let registry = registry();
        let (a, lock_a, _dir_a) = device().await;
        let (b, lock_b, _dir_b) = device().await;
        lock_a.0.secret_box("messenger").put("k", b"of a").await.unwrap();
        lock_b.0.secret_box("messenger").put("k", b"of b").await.unwrap();
        // As 4.0.7 sends a row it made: nothing about the lock.
        let mut row = key_row(&a, &registry).await;
        for column in ["lock_hash", "lock_kind", "lock_hint"] {
            row.insert(column.into(), Value::Null);
        }

        let table = registry.table_of(VAULT_KEY_ENTITY).unwrap();
        let put = put_row(
            &Host::States(&lock_b),
            &b.db,
            &b.app_data_dir,
            table,
            veydan_lock::ROW_ID,
            row,
            &mut HashMap::new(),
        )
        .await
        .unwrap();
        let Put::Done { synced_hash, .. } = put else { panic!("written") };
        let now = key_row(&b, &registry).await;
        assert_eq!(now["lock_kind"], json!("none"), "the lock of the session is written");
        assert_ne!(synced_hash, payload_hash(&Value::Object(now)), "and goes out with the next collect");
        a.db.close().await;
        b.db.close().await;
    }

    fn pair(salt: &str, wrap: &str) -> (Option<String>, Option<String>) {
        (Some(salt.into()), Some(wrap.into()))
    }

    #[test]
    fn a_row_without_the_column_keeps_the_version_unless_its_wrap_changed() {
        let local = pair("salt", "wrap");
        let same = json!({ "recovery_salt": "salt", "recovery_wrapped_key": "wrap" });
        let same = same.as_object().unwrap();
        assert_eq!(recovery_version_of(Some(&local), same), None);
        // A payload that leaves the columns out changes nothing either.
        assert_eq!(recovery_version_of(Some(&local), &Map::new()), None);
        // No local row: the default of the column stands.
        assert_eq!(recovery_version_of(None, same), None);
        for changed in [
            json!({ "recovery_salt": "other", "recovery_wrapped_key": "wrap" }),
            json!({ "recovery_salt": "salt", "recovery_wrapped_key": "other" }),
            json!({ "recovery_salt": null, "recovery_wrapped_key": null }),
        ] {
            assert_eq!(
                recovery_version_of(Some(&local), changed.as_object().unwrap()),
                Some(json!(1)),
                "{changed}"
            );
        }
        let none = (None, None);
        let set = json!({ "recovery_salt": "s", "recovery_wrapped_key": "w" });
        assert_eq!(
            recovery_version_of(Some(&none), set.as_object().unwrap()),
            Some(json!(1))
        );
    }

    /// Platform-spec 8.1: a client without the column (4.0.7, 5.x before C3)
    /// changes the password; the row comes without `recovery_version` and
    /// with the same second wrap, and the Recovery Key of 12 words still
    /// opens the lock here. A second wrap it rewrote is one by a code.
    #[tokio::test]
    async fn a_password_changed_without_the_column_keeps_the_recovery_key_of_12_words() {
        let registry = registry();
        let (a, lock_a, _dir_a) = device().await;
        let (b, lock_b, _dir_b) = device().await;
        let words = lock_a
            .0
            .set(Some("4821".into()), None, Some("pin".into()), None)
            .await
            .unwrap()
            .expect("the recovery key");
        let published = key_row(&a, &registry).await;
        assert_eq!(published["recovery_version"], json!(2));

        // B takes the row of A as 5.x publishes it: the column travels.
        put(&b, &lock_b, &registry, published).await;
        assert_eq!(key_row(&b, &registry).await["recovery_version"], json!(2));
        assert_eq!(lock_b.0.status().await.recovery_version, Some(2));
        lock_b.0.recovery_check(&words).await.unwrap();

        // A changes its password on a client without the column.
        lock_a
            .0
            .set(Some("secret words".into()), Some("4821".into()), None, None)
            .await
            .unwrap();
        let mut from_old_client = key_row(&a, &registry).await;
        from_old_client.remove("recovery_version");
        assert_ne!(from_old_client["wrapped_key"], key_row(&b, &registry).await["wrapped_key"]);
        put(&b, &lock_b, &registry, from_old_client.clone()).await;
        let row = key_row(&b, &registry).await;
        assert_eq!(row["recovery_version"], json!(2));
        assert_eq!(row["wrapped_key"], from_old_client["wrapped_key"]);
        lock_b.0.recovery_check(&words).await.unwrap();
        assert!(lock_b.0.unlock("secret words").await.unwrap());

        // The old client rewrote the second wrap: only a code could have made it.
        from_old_client.insert("recovery_salt".into(), json!("b3RoZXItc2FsdC0xNi0xNjE2"));
        from_old_client.insert("recovery_wrapped_key".into(), json!("b3RoZXItd3JhcA=="));
        put(&b, &lock_b, &registry, from_old_client).await;
        let row = key_row(&b, &registry).await;
        assert_eq!(row["recovery_version"], json!(1));
        assert_eq!(lock_b.0.status().await.recovery_version, Some(1));
        assert_eq!(
            lock_b.0.recovery_check(&words).await.unwrap_err(),
            veydan_lock::Error::RecoveryInvalid
        );

        // What 5.x publishes carries every key of 4.0.7 and the column.
        let columns = veydan_lock::SYNC_TABLE.columns;
        for key in [
            "vault_id",
            "crypto_version",
            "kdf_algorithm",
            "kdf_salt",
            "kdf_memory",
            "kdf_iterations",
            "kdf_parallelism",
            "wrapped_key",
            "recovery_salt",
            "recovery_wrapped_key",
            "lock_hash",
            "lock_kind",
            "lock_hint",
            "created_at",
            "updated_at",
            "recovery_version",
        ] {
            assert!(columns.contains(&key), "{key}");
        }
        a.db.close().await;
        b.db.close().await;
    }

    /// Platform-spec 8.1, `recovery_holder`: who holds the recovery of the
    /// lock travels with the key row, so a device (or a product) that
    /// knows nothing of the account's Recovery Key issues no words of its
    /// own for a row another device marked. A row from a client without
    /// the column — a change of the PIN, a reset that made another key —
    /// leaves the word this device has.
    #[tokio::test]
    async fn who_holds_the_recovery_travels_with_the_row_and_outlives_a_row_without_the_column() {
        let registry = registry();
        let (a, lock_a, _dir_a) = device().await;
        let (b, lock_b, _dir_b) = device().await;
        // A: the account has its words, the lock none yet.
        assert!(lock_a.0.recovery_hold().await.unwrap());
        let published = key_row(&a, &registry).await;
        assert_eq!(published["recovery_holder"], json!(1));
        assert!(veydan_lock::SYNC_TABLE.columns.contains(&"recovery_holder"));

        // B takes the row and sets the first PIN: no words of the lock.
        assert!(!lock_b.0.status().await.recovery_held);
        put(&b, &lock_b, &registry, published).await;
        assert!(lock_b.0.status().await.recovery_held);
        let words = lock_b.0.set(Some("4821".into()), None, Some("pin".into()), None).await.unwrap();
        assert_eq!(words, None);
        assert_eq!(
            lock_b.0.recovery_regenerate("4821").await.unwrap_err(),
            veydan_lock::Error::RecoveryHeld
        );

        // A client without the column changes the PIN: the row it sends
        // says nothing of the holder, and B keeps what it has.
        lock_b.0.set(Some("7777".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        let mut from_old_client = key_row(&b, &registry).await;
        assert_eq!(from_old_client.remove("recovery_holder"), Some(json!(1)));
        from_old_client.insert("updated_at".into(), json!("2099-01-01T00:00:00+00:00"));
        put(&b, &lock_b, &registry, from_old_client).await;
        assert!(lock_b.0.status().await.recovery_held);

        // A row of another key from such a client (it reset its vault).
        let (c, lock_c, _dir_c) = device().await;
        lock_c.0.ensure_key().await.unwrap();
        let mut reset_elsewhere = key_row(&c, &registry).await;
        reset_elsewhere.remove("recovery_holder");
        assert_ne!(reset_elsewhere["vault_id"], key_row(&b, &registry).await["vault_id"]);
        put(&b, &lock_b, &registry, reset_elsewhere).await;
        let status = lock_b.0.status().await;
        assert!(status.recovery_held && !status.has_recovery, "{status:?}");

        // A device that knows the column and says «nobody holds» is heard:
        // the row is one, the last writer wins.
        let mut released = key_row(&b, &registry).await;
        released.insert("recovery_holder".into(), json!(0));
        put(&b, &lock_b, &registry, released).await;
        assert!(!lock_b.0.status().await.recovery_held);
        a.db.close().await;
        b.db.close().await;
        c.db.close().await;
    }

    /// A device with its sync over a folder: the key row of its lock goes
    /// through whole cycles (`crate::cycle`, what `run_cycle` runs in the
    /// app), its hooks finding the lock.
    struct Synced {
        core: Core,
        lock: Locked,
        sync: crate::SyncManager,
        _dir: tempfile::TempDir,
    }

    impl Synced {
        async fn new(storage: &std::path::Path) -> Synced {
            Synced::with(storage, device().await, registry()).await
        }

        /// A device with the data file and the registry given.
        async fn with(
            storage: &std::path::Path,
            (core, lock, dir): (Core, Locked, tempfile::TempDir),
            registry: Registry,
        ) -> Synced {
            let cfg = crate::config::SyncConfig {
                enabled: true,
                backend: "folder".into(),
                folder_path: storage.to_string_lossy().into_owned(),
                ..crate::config::SyncConfig::default()
            };
            crate::config::save_config(&core.db, &cfg).await.unwrap();
            let sync = crate::SyncManager::new(registry);
            sync.mark_ready();
            Synced { core, lock, sync, _dir: dir }
        }

        async fn bind(&self, vault_id: &str, vmk: &veydan_sync::Vmk) {
            crate::join::bind(&self.core.db, self.sync.registry(), vault_id, vmk).await.unwrap();
        }

        async fn cycle(&self) {
            crate::cycle(Host::States(&self.lock), &self.core, &self.sync).await.unwrap();
        }

        async fn row(&self) -> Map<String, Value> {
            key_row(&self.core, self.sync.registry()).await
        }
    }

    /// Two devices of one vault with one key row, behind `pin`.
    async fn two_devices(pin: &str) -> (Synced, Synced, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let (engine, vmk) = veydan_sync::Engine::create(
            Box::new(veydan_sync::LocalDir::new(folder.path())),
            "of the vault",
            "maker",
        )
        .await
        .unwrap();
        let vault_id = engine.vault_id().to_string();
        let (a, b) = (Synced::new(folder.path()).await, Synced::new(folder.path()).await);
        a.lock.0.set(Some(pin.into()), None, Some("pin".into()), None).await.unwrap();
        a.bind(&vault_id, &vmk).await;
        a.cycle().await;
        a.cycle().await;
        b.bind(&vault_id, &vmk).await;
        b.cycle().await;
        b.cycle().await;
        assert!(b.lock.0.unlock(pin).await.unwrap(), "the lock of A, on B");
        assert_eq!(a.row().await, b.row().await);
        (a, b, folder)
    }

    /// Review of pq/fork, round 2 (1): the module `cloud` tells the key row
    /// who holds its recovery whenever it learns it — at an unlock, offline,
    /// before the device read the vault. A row is published whole and the
    /// newest op wins: that write sent the row of the device that fell
    /// behind over what the others wrote since. The phone changed the PIN
    /// (or issued new words: a new second wrap); the laptop, not having
    /// pulled yet, was told «the account holds the recovery», and its row
    /// — the old PIN, the old wrap — won everywhere: the PIN went back, the
    /// words just written down stopped opening the lock. Through whole
    /// cycles of two devices over one vault: the word of the laptop goes out
    /// only after its cycle applied what it pulled, with the row of the
    /// phone, and both end with the phone's PIN and wrap and the laptop's
    /// word. The same for the word taken back (`recovery_release`).
    #[tokio::test]
    async fn the_word_of_who_holds_the_recovery_never_takes_a_newer_row_back() {
        let (a, b, _folder) = two_devices("4821").await;

        // B, the phone: the person changes the PIN. A has not read it.
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        let of_b = b.row().await;
        assert_ne!(of_b["lock_hash"], a.row().await["lock_hash"]);
        // A is told that the account holds the recovery (`second_wrap::mark`
        // → `Lock::recovery_hold`), and syncs.
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        let of_a = a.row().await;
        assert_eq!(of_a["lock_hash"], of_b["lock_hash"], "the PIN of B is on A");
        assert_eq!(of_a["wrapped_key"], of_b["wrapped_key"]);
        assert_eq!(of_a["recovery_holder"], json!(1), "the word of A stays");
        b.cycle().await;
        assert_eq!(b.row().await, of_a, "both: the PIN of B, the word of A");
        assert!(b.lock.0.status().await.recovery_held);
        b.lock.0.lock();
        assert!(b.lock.0.unlock("1357").await.unwrap(), "the PIN the person set stands");
        a.lock.0.refresh_after_sync().await;
        assert!(a.lock.0.unlock("1357").await.unwrap());
        // Nothing left to send: the next cycles change no row.
        a.cycle().await;
        b.cycle().await;
        assert_eq!(a.row().await, of_a);
        assert_eq!(b.row().await, of_a);

        // B issues new words: a second wrap under another key. A, not
        // having read it, takes its word back.
        let rk = [0x5a; 16];
        let prepared = b.lock.0.recovery_prepare_v2("1357", &rk).await.unwrap();
        b.lock.0.recovery_store_v2(&prepared).await.unwrap();
        b.cycle().await;
        assert!(a.lock.0.recovery_release().await.unwrap());
        assert_eq!(a.lock.0.recovery_is_under(&rk).await.unwrap(), Some(false), "A has the old wrap still");
        a.cycle().await;
        assert_eq!(a.lock.0.recovery_is_under(&rk).await.unwrap(), Some(true), "the wrap of B is on A");
        assert_eq!(a.row().await["recovery_holder"], json!(0), "the word of A stays");
        b.cycle().await;
        assert_eq!(b.row().await, a.row().await);
        assert_eq!(b.lock.0.recovery_is_under(&rk).await.unwrap(), Some(true), "the words just issued open the lock");
        assert!(!b.lock.0.status().await.recovery_held);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// The same word on a device that reads nothing new: it goes out in
    /// the cycle that follows, and a device offline sends nothing — its
    /// cycle fails before the push after the apply.
    #[tokio::test]
    async fn the_word_of_who_holds_the_recovery_reaches_the_other_devices() {
        let (a, b, folder) = two_devices("4821").await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        let before = b.row().await;
        a.cycle().await;
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held);
        let mut held = before.clone();
        held.insert("recovery_holder".into(), json!(1));
        assert_eq!(b.row().await, held, "that column alone");
        // A row the person edited is another matter: it goes with the
        // collect, as before.
        a.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        a.cycle().await;
        b.cycle().await;
        assert_eq!(b.row().await["lock_hash"], a.row().await["lock_hash"]);
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// The states of the key row as a build before `recovery_holder` left
    /// them on this device: the set of columns it kept has no such column,
    /// and the hash of the row was taken without it.
    async fn as_before_the_holder_column(device: &Synced) {
        as_before_the_column(device, "recovery_holder").await;
    }

    /// The states of the key row as a build that did not sync `column`
    /// left them.
    async fn as_before_the_column(device: &Synced, column: &str) {
        let db = &device.core.db;
        let key = format!("sync_row_shape:{VAULT_KEY_ENTITY}");
        let shape = veydan_core::settings::get(db, &key).await.expect("the set of this build");
        let before = shape.replace(&format!("{column},"), "");
        assert_ne!(before, shape);
        veydan_core::settings::set(db, &key, &before).await.unwrap();
        let mut row = device.row().await;
        row.remove(column);
        let mut state =
            crate::state::load_row_state(db, VAULT_KEY_ENTITY, veydan_lock::ROW_ID).await.unwrap().expect("a state");
        state.synced_hash = crate::rows::payload_hash(&Value::Object(row));
        crate::state::save_row_state(db, &state).await.unwrap();
    }

    /// The HLC of the op the key row of `device` stands at.
    async fn head_of(device: &Synced) -> Option<veydan_sync::Hlc> {
        crate::state::load_row_state(&device.core.db, VAULT_KEY_ENTITY, veydan_lock::ROW_ID)
            .await
            .unwrap()
            .and_then(|state| state.head_hlc)
    }

    /// Review of pq/fork, round 3 (A): the device comes from a build that
    /// did not sync `recovery_holder`, and the module `cloud` tells its
    /// row who holds the recovery before the first cycle of the new build
    /// — at the first unlock. The states take the hash by the new set of
    /// columns only for a row that still hashes as synced by the old one,
    /// and this row does: the word changes that column alone. Taken with
    /// the word already in it, the hash left no difference, and the word
    /// was never published: the other devices and products kept issuing
    /// words of the lock. A column of that kind new to the set is hashed
    /// at its default, so the row differs by it alone and goes out after
    /// the apply — with a newer row of another device, never over it.
    #[tokio::test]
    async fn the_word_said_before_the_first_cycle_of_a_build_that_syncs_it_reaches_the_other_devices() {
        let (a, b, folder) = two_devices("4821").await;
        as_before_the_holder_column(&a).await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held, "the word reached the other device");
        assert_eq!(a.row().await, b.row().await);
        // Once: the next cycles have nothing to say.
        let head = head_of(&b).await;
        a.cycle().await;
        b.cycle().await;
        assert_eq!(head_of(&b).await, head);
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;

        // And the other device changed the PIN meanwhile: its row is
        // applied, the word is kept and goes out with it.
        let (a, b, folder) = two_devices("4821").await;
        as_before_the_holder_column(&a).await;
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        b.cycle().await;
        assert_eq!(a.row().await, b.row().await);
        assert_eq!(b.row().await["recovery_holder"], json!(1));
        b.lock.0.lock();
        assert!(b.lock.0.unlock("1357").await.unwrap(), "the PIN of B stays");
        // A row without the word is as before: no op for a new column.
        let (c, d, other) = two_devices("4821").await;
        as_before_the_holder_column(&c).await;
        let head = head_of(&d).await;
        c.cycle().await;
        d.cycle().await;
        assert_eq!(head_of(&d).await, head, "no op of a row that did not change");
        // Nor for a word that was synced by the old set already, when
        // another column is the new one.
        assert!(c.lock.0.recovery_hold().await.unwrap());
        c.cycle().await;
        d.cycle().await;
        assert!(d.lock.0.status().await.recovery_held);
        as_before_the_column(&c, "recovery_version").await;
        // (Nor is a log read again for it: the word was never dropped.)
        crate::rows::reread_new_quiet(&c.core.db, c.sync.registry()).await.unwrap();
        assert_eq!(settings::get(&c.core.db, crate::state::REREAD_KEY).await, None);
        let head = head_of(&d).await;
        c.cycle().await;
        d.cycle().await;
        assert_eq!(head_of(&d).await, head, "a word that was synced is not said again");
        drop((folder, other));
        for device in [&a, &b, &c, &d] {
            device.core.db.close().await;
        }
    }
    const THINGS: Schema = Schema {
        module: "things",
        steps: &["CREATE TABLE things (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL)"],
    };
    const WITH_THINGS: &[&str] = &["password_vault", "setting", "label", "thing"];
    const PLAN_WITH_THINGS: Plan = Plan {
        collect: &[Step::rows("rows", None, "app", WITH_THINGS)],
        apply: &[Step::rows("rows", None, "app", WITH_THINGS)],
        late: &[],
    };

    /// A thing is in use for good: its tombstone comes again every cycle.
    fn in_use<'a>(
        _host: &'a Host<'a>,
        _core: &'a Core,
        _id: &'a str,
    ) -> BoxFuture<'a, CmdResult<crate::registry::Deletion>> {
        Box::pin(async { Ok(crate::registry::Deletion::Later) })
    }

    /// A device that also syncs things, whose tombstones it never takes.
    async fn with_things(storage: &std::path::Path) -> Synced {
        let mut registry = Registry::new();
        registry.add("things", |registry| {
            registry.table(
                crate::registry::TableSpec::plain("thing", "things", &["name"]),
                Hooks { on_delete: Some(in_use), ..Hooks::default() },
            )
        });
        let registry = registry.finish(&PLAN_WITH_THINGS).unwrap();
        let device = device_with(&[veydan_core::SCHEMA, crate::SCHEMA, LOCK, THINGS]).await;
        Synced::with(storage, device, registry).await
    }

    /// Review of pq/fork, round 3: the word of who holds the recovery
    /// went out after the apply only when nothing of the cycle waited —
    /// and an op that waits every cycle (a row in use, a parent that
    /// never comes) kept the word in for good: the other devices went on
    /// issuing words of the lock. What matters is the key row alone: the
    /// word goes out when no op of that row which the cycle pulled is
    /// still to be applied, whatever else of the cycle waits; and stays
    /// in while one is.
    #[tokio::test]
    async fn the_word_goes_out_while_an_op_of_another_row_waits_and_not_before_the_key_row_is_read() {
        let folder = tempfile::tempdir().unwrap();
        let (engine, vmk) = veydan_sync::Engine::create(
            Box::new(veydan_sync::LocalDir::new(folder.path())),
            "of the vault",
            "maker",
        )
        .await
        .unwrap();
        let vault_id = engine.vault_id().to_string();
        let (a, b) = (with_things(folder.path()).await, with_things(folder.path()).await);
        a.lock.0.set(Some("4821".into()), None, Some("pin".into()), None).await.unwrap();
        a.bind(&vault_id, &vmk).await;
        a.cycle().await;
        a.cycle().await;
        b.bind(&vault_id, &vmk).await;
        b.cycle().await;
        b.cycle().await;
        assert_eq!(a.row().await, b.row().await);
        // A thing of B reaches A, and its tombstone waits there for good.
        sqlx::query("INSERT INTO things (id, name) VALUES ('t-1', 'a thing')").execute(&b.core.db).await.unwrap();
        b.cycle().await;
        a.cycle().await;
        sqlx::query("DELETE FROM things").execute(&b.core.db).await.unwrap();
        b.cycle().await;
        a.cycle().await;
        let things = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM things").fetch_one(&a.core.db).await.unwrap()
        };
        assert_eq!(things().await, 1, "the tombstone waits");

        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        assert_eq!(things().await, 1, "and waited in this cycle too");
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held, "the word went out all the same");
        assert_eq!(a.row().await, b.row().await);

        // An op of the key row that the cycle pulled and did not apply
        // keeps the word in: the row is not the vault's yet.
        assert!(a.lock.0.recovery_release().await.unwrap());
        let table = a.sync.registry().table_of(VAULT_KEY_ENTITY).unwrap();
        let head = head_of(&a).await.expect("a head");
        let pulled = |wall_ms: u64| veydan_sync::Op {
            entity_type: VAULT_KEY_ENTITY.into(),
            entity_id: veydan_lock::ROW_ID.into(),
            hlc: veydan_sync::Hlc { wall_ms, counter: 0, device_id: "peer".into() },
            deleted: false,
            payload: json!({}),
        };
        let mut clock = veydan_sync::HlcClock::new("here", None);
        let quiet = crate::rows::collect_quiet(&a.core, &mut clock, &[table], None, &[pulled(head.wall_ms + 1)])
            .await
            .unwrap();
        assert!(quiet.ops.is_empty(), "a newer op of the row is still to be applied");
        let quiet = crate::rows::collect_quiet(&a.core, &mut clock, &[table], None, &[pulled(head.wall_ms - 1)])
            .await
            .unwrap();
        assert_eq!(quiet.ops.len(), 1, "an op the row is past keeps nothing in");
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// The chunks of the logs in the vault folder, by path.
    fn chunks(folder: &std::path::Path) -> std::collections::BTreeSet<std::path::PathBuf> {
        let mut found = std::collections::BTreeSet::new();
        for device in std::fs::read_dir(folder.join("devices")).unwrap() {
            let log = device.unwrap().path().join("log");
            if let Ok(files) = std::fs::read_dir(log) {
                found.extend(files.map(|file| file.unwrap().path()));
            }
        }
        found
    }

    /// Review of pq/fork, round 4 (C1): the word goes out after the apply
    /// as the row the cycle read from the vault — and a log the cycle
    /// could not read is not read. The phone changed the PIN, and its
    /// chunk is still on its way (the file is there, cut short); the
    /// laptop, told who holds the recovery, applied nothing of the phone
    /// and published its row — the old PIN — over the newer op it could
    /// not see. A cycle that left a log unread says nothing; the next
    /// one, which reads it, does.
    #[tokio::test]
    async fn the_word_waits_for_a_cycle_that_read_every_log() {
        let (a, b, folder) = two_devices("4821").await;
        let before = chunks(folder.path());
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        let new: Vec<_> = chunks(folder.path()).difference(&before).cloned().collect();
        assert_eq!(new.len(), 1, "the chunk of the PIN of B");
        let whole = std::fs::read(&new[0]).unwrap();
        std::fs::write(&new[0], &whole[..whole.len() / 2]).unwrap();

        assert!(a.lock.0.recovery_hold().await.unwrap());
        let head = head_of(&a).await;
        a.cycle().await;
        assert_eq!(head_of(&a).await, head, "nothing said while a log is unread");
        // The chunk landed.
        std::fs::write(&new[0], &whole).unwrap();
        a.cycle().await;
        b.cycle().await;
        assert_eq!(a.row().await, b.row().await);
        assert_eq!(b.row().await["recovery_holder"], json!(1));
        b.lock.0.lock();
        assert!(b.lock.0.unlock("1357").await.unwrap(), "the PIN of B stays");
        a.lock.0.lock();
        assert!(a.lock.0.unlock("1357").await.unwrap(), "and reached A");
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// And a log that never reads does not keep the word in for good: the
    /// products without the Cloud module learn who holds the recovery from
    /// this word alone, and would go on issuing words of the lock. After
    /// `QUIET_WAIT_CYCLES` cycles the word goes out as it is, and the
    /// count starts anew for the next one.
    #[tokio::test]
    async fn the_word_does_not_wait_for_good_for_a_log_that_stays_unread() {
        let (a, b, folder) = two_devices("4821").await;
        let before = chunks(folder.path());
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        let new: Vec<_> = chunks(folder.path()).difference(&before).cloned().collect();
        let whole = std::fs::read(&new[0]).unwrap();
        std::fs::write(&new[0], &whole[..whole.len() / 2]).unwrap();

        assert!(a.lock.0.recovery_hold().await.unwrap());
        let head = head_of(&a).await;
        for _ in 0..crate::state::QUIET_WAIT_CYCLES {
            a.cycle().await;
            assert_eq!(head_of(&a).await, head, "the word waits");
        }
        a.cycle().await;
        assert_ne!(head_of(&a).await, head, "and goes out");
        assert_eq!(settings::get(&a.core.db, crate::state::QUIET_WAIT_KEY).await, None);
        // (B reads its own log at a cycle: the file is whole for it.)
        std::fs::write(&new[0], &whole).unwrap();
        b.cycle().await;
        assert_eq!(b.row().await["recovery_holder"], json!(1));
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// The key row as a build before `recovery_holder` left it after an
    /// op that named the column: the column dropped — nobody holds —,
    /// the head at the op, the hash and the set of columns without it.
    async fn as_read_before_the_holder_column(device: &Synced) {
        sqlx::query("UPDATE password_vault SET recovery_holder = 0").execute(&device.core.db).await.unwrap();
        as_before_the_holder_column(device).await;
        assert!(!device.lock.0.status().await.recovery_held);
    }

    /// Review of pq/fork, round 4 (G): a product still on the build before
    /// `recovery_holder` read the op «the account holds the recovery»,
    /// dropped the column it did not know and moved its head past the op.
    /// Updated, its row says that nobody holds, and no pull brings the op
    /// again: Pass and Notes, which have no Cloud module to ask, went on
    /// issuing words of the lock while the account had its own. The first
    /// cycle of the build that knows the column reads the logs again for
    /// the row and takes the column from the newest op that names it —
    /// without an op of its own, once.
    #[tokio::test]
    async fn a_word_dropped_by_the_build_before_the_column_is_read_again_from_the_log() {
        let (a, b, folder) = two_devices("4821").await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        b.cycle().await;
        as_read_before_the_holder_column(&b).await;
        let heads = (head_of(&a).await, head_of(&b).await);
        assert_eq!(heads.0, heads.1, "the head of B is at the op of A");
        // The update: the first cycle of this build.
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held, "read again from the log of A");
        assert_eq!(a.row().await, b.row().await);
        // Nothing is said for it, and the read is over.
        a.cycle().await;
        b.cycle().await;
        assert_eq!((head_of(&a).await, head_of(&b).await), heads);
        assert_eq!(settings::get(&b.core.db, crate::state::REREAD_KEY).await, None);
        assert_eq!(settings::get(&b.core.db, crate::state::QUIET_REREAD_KEY).await, None);
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;

        // The product changed its PIN since, on the old build: the head
        // is its own op, which names no such column and left it as it was
        // on every device that knows it. The word is below the head.
        let (a, b, folder) = two_devices("4821").await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        b.cycle().await;
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        a.cycle().await;
        as_read_before_the_holder_column(&b).await;
        assert!(head_of(&a).await == head_of(&b).await && head_of(&b).await.unwrap().device_id != heads.0.unwrap().device_id);
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held, "the word below the head");
        assert_eq!(a.row().await, b.row().await);
        b.lock.0.lock();
        assert!(b.lock.0.unlock("1357").await.unwrap(), "nothing else of the row is taken back");
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;

        // A word of this device said since the update is newer than
        // anything read again: the old op of the other device («nobody
        // holds», with its PIN) does not take it back, and the word goes
        // out after the apply, the logs having been read.
        let (a, b, folder) = two_devices("4821").await;
        b.lock.0.set(Some("1357".into()), Some("4821".into()), Some("pin".into()), None).await.unwrap();
        b.cycle().await;
        a.cycle().await;
        as_read_before_the_holder_column(&a).await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        assert!(a.lock.0.status().await.recovery_held, "the word of this device stays");
        b.cycle().await;
        assert!(b.lock.0.status().await.recovery_held, "and reaches the other");
        assert_eq!(a.row().await, b.row().await);
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// The logs are not always read again in one cycle (a log that did not
    /// read at first comes later): the column is taken from the newest op
    /// that names it whatever the order they come in, and an op applied
    /// whole meanwhile counts among them.
    #[tokio::test]
    async fn the_column_read_again_is_of_the_newest_op_in_whatever_order_the_logs_read() {
        let (a, b, folder) = two_devices("4821").await;
        let head = head_of(&b).await.unwrap();
        let registry = b.sync.registry();
        let tables = registry.rows(&[VAULT_KEY_ENTITY]);
        let host = Host::States(&b.lock);
        let op = |wall_ms: u64, holder: i64, row: &Map<String, Value>| {
            let mut payload = row.clone();
            payload.insert("recovery_holder".into(), json!(holder));
            veydan_sync::Op {
                entity_type: VAULT_KEY_ENTITY.into(),
                entity_id: veydan_lock::ROW_ID.into(),
                hlc: veydan_sync::Hlc { wall_ms, counter: 0, device_id: "another".into() },
                deleted: false,
                payload: Value::Object(payload),
            }
        };
        let row = b.row().await;
        let held = || async { b.lock.0.status().await.recovery_held };
        // Outside such a read an op below the head says nothing.
        crate::rows::apply_ops(&host, &b.core, &tables, &[op(head.wall_ms - 10, 1, &row)]).await.unwrap();
        assert!(!held().await);

        crate::state::reread_quiet(&b.core.db, registry, VAULT_KEY_ENTITY).await.unwrap();
        // An op that does not name the column, or names what it cannot
        // hold, leaves it, and is not what the column is known from.
        let mut without = op(head.wall_ms - 8, 1, &row);
        without.payload.as_object_mut().unwrap().remove("recovery_holder");
        crate::rows::apply_ops(&host, &b.core, &tables, &[without, op(head.wall_ms - 7, 7, &row)]).await.unwrap();
        assert_eq!(b.row().await["recovery_holder"], json!(0));
        crate::rows::apply_ops(&host, &b.core, &tables, &[op(head.wall_ms - 10, 1, &row)]).await.unwrap();
        assert!(held().await, "the op that names the column");
        // An older one, from a log read a cycle later.
        crate::rows::apply_ops(&host, &b.core, &tables, &[op(head.wall_ms - 20, 0, &row)]).await.unwrap();
        assert!(held().await, "an older op brings nothing");
        assert_eq!(head_of(&b).await.unwrap(), head, "the row stands where it stood");
        // An op above the head is applied whole, and is the newest that
        // names the column from then on.
        crate::rows::apply_ops(&host, &b.core, &tables, &[op(head.wall_ms + 10, 0, &row)]).await.unwrap();
        assert!(!held().await);
        crate::rows::apply_ops(&host, &b.core, &tables, &[op(head.wall_ms - 5, 1, &row)]).await.unwrap();
        assert!(!held().await, "an op older than the one applied whole brings nothing");
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

    /// Review of pq/fork, round 5: the cycles a word waited are counted in
    /// a row, and a word that went away without a push (taken back, or
    /// brought by an op) left the count standing — the next word waited
    /// fewer cycles for a log that did not read. A cycle that read every
    /// log starts the count anew.
    #[tokio::test]
    async fn a_word_that_went_away_leaves_no_count_for_the_next_one() {
        let (a, b, folder) = two_devices("4821").await;
        let cut = |pin: &'static str, old: &'static str| {
            let (b, folder) = (&b, folder.path());
            async move {
                let before = chunks(folder);
                b.lock.0.set(Some(pin.into()), Some(old.into()), Some("pin".into()), None).await.unwrap();
                b.cycle().await;
                let new: Vec<_> = chunks(folder).difference(&before).cloned().collect();
                let whole = std::fs::read(&new[0]).unwrap();
                std::fs::write(&new[0], &whole[..whole.len() / 2]).unwrap();
                (new[0].clone(), whole)
            }
        };
        let (chunk, whole) = cut("1357", "4821").await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        a.cycle().await;
        a.cycle().await;
        assert_eq!(settings::get(&a.core.db, crate::state::QUIET_WAIT_KEY).await.as_deref(), Some("2"));
        // The word is taken back; the chunk lands, and the cycle reads it.
        assert!(a.lock.0.recovery_release().await.unwrap());
        std::fs::write(&chunk, &whole).unwrap();
        a.cycle().await;
        assert_eq!(settings::get(&a.core.db, crate::state::QUIET_WAIT_KEY).await, None);
        // The next word waits its whole five cycles.
        b.cycle().await;
        let (chunk, whole) = cut("2468", "1357").await;
        assert!(a.lock.0.recovery_hold().await.unwrap());
        let head = head_of(&a).await;
        for _ in 0..crate::state::QUIET_WAIT_CYCLES {
            a.cycle().await;
            assert_eq!(head_of(&a).await, head, "the word waits");
        }
        a.cycle().await;
        assert_ne!(head_of(&a).await, head, "and goes out");
        std::fs::write(&chunk, &whole).unwrap();
        drop(folder);
        a.core.db.close().await;
        b.core.db.close().await;
    }

}
