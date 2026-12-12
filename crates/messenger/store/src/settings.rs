// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

//! Key/value settings private to the messenger (`msg_settings`).
//! Keys are `<area>.<name>`, e.g. `relays.silent_mode`.

use crate::{storage, Store};
use messenger_core::Result;

pub async fn get(store: &Store, key: &str) -> Result<Option<String>> {
    sqlx::query_scalar::<_, String>("SELECT value FROM msg_settings WHERE key = ?")
        .bind(key)
        .fetch_optional(store.pool())
        .await
        .map_err(storage)
}

pub async fn set(store: &Store, key: &str, value: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO msg_settings (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(store.pool())
    .await
    .map_err(storage)?;
    Ok(())
}

pub async fn delete(store: &Store, key: &str) -> Result<()> {
    sqlx::query("DELETE FROM msg_settings WHERE key = ?")
        .bind(key)
        .execute(store.pool())
        .await
        .map_err(storage)?;
    Ok(())
}

/// Deletes every key of `keys` in one transaction: all go, or, when the
/// store fails, none.
pub async fn delete_all(store: &Store, keys: &[&str]) -> Result<()> {
    let mut tx = store.pool().begin().await.map_err(storage)?;
    for key in keys {
        sqlx::query("DELETE FROM msg_settings WHERE key = ?")
            .bind(*key)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
    }
    tx.commit().await.map_err(storage)
}

/// Whether a key is kept that is `prefix` or begins with it.
pub async fn any_under(store: &Store, prefix: &str) -> Result<bool> {
    sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM msg_settings WHERE substr(key, 1, length(?)) = ?)")
        .bind(prefix)
        .bind(prefix)
        .fetch_one(store.pool())
        .await
        .map(|n| n != 0)
        .map_err(storage)
}

pub async fn get_bool(store: &Store, key: &str, default: bool) -> Result<bool> {
    Ok(match get(store, key).await?.as_deref() {
        Some("1") | Some("true") => true,
        Some("0") | Some("false") => false,
        _ => default,
    })
}

pub async fn set_bool(store: &Store, key: &str, value: bool) -> Result<()> {
    set(store, key, if value { "1" } else { "0" }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn set_get_delete_roundtrip() {
        let store = Store::open_in_memory().await.unwrap();
        assert_eq!(get(&store, "a.b").await.unwrap(), None);
        set(&store, "a.b", "1").await.unwrap();
        assert_eq!(get(&store, "a.b").await.unwrap().as_deref(), Some("1"));
        set(&store, "a.b", "2").await.unwrap();
        assert_eq!(get(&store, "a.b").await.unwrap().as_deref(), Some("2"));
        assert!(!get_bool(&store, "a.b", false).await.unwrap());
        set_bool(&store, "a.flag", true).await.unwrap();
        assert!(get_bool(&store, "a.flag", false).await.unwrap());
        assert!(get_bool(&store, "missing", true).await.unwrap());
        delete(&store, "a.b").await.unwrap();
        assert_eq!(get(&store, "a.b").await.unwrap(), None);
        set(&store, "a.c", "1").await.unwrap();
        delete_all(&store, &["a.c", "a.flag", "a.none"]).await.unwrap();
        assert_eq!((get(&store, "a.c").await.unwrap(), get(&store, "a.flag").await.unwrap()), (None, None));
    }

    #[tokio::test]
    async fn any_under_finds_the_key_and_those_that_begin_with_it() {
        let store = Store::open_in_memory().await.unwrap();
        assert!(!any_under(&store, "pq.none.ab").await.unwrap());
        set(&store, "pq.none.abc", "1").await.unwrap();
        assert!(!any_under(&store, "pq.none.abd").await.unwrap(), "another key");
        assert!(!any_under(&store, "pq.none.abcd").await.unwrap(), "longer than the key kept");
        assert!(any_under(&store, "pq.none.abc").await.unwrap());
        set(&store, "pq.none.ef@server", "1").await.unwrap();
        assert!(any_under(&store, "pq.none.ef").await.unwrap(), "of a server");
        assert!(!any_under(&store, "pq.none.e%").await.unwrap(), "no pattern: the prefix as it is");
    }
}
