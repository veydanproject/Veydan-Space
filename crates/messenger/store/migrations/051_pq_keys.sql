-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- The post-quantum keys of accounts (internal/messenger-wire.md §3, «Запись
-- ключа (kind 10390)»; internal/pq-plan.md §3, decision D4): the key record
-- each account publishes, as this device last took it, mine among them.
-- The table is a ratchet (`messenger_store::pq_keys::apply`): a key is
-- replaced only by a greater generation, never by another key under the
-- same one, never by a smaller one, and never forgotten because a relay
-- stopped holding the record or its author deleted it.
--
--   pubkey               hex of the account
--   generation           `gen` of the record kept
--   kem_key              the ML-KEM-768 public key, 1184 bytes
--   event_id             the id of the record kept (the newest of that key)
--   event_created_at     its `created_at`
--   first_seen_at        when this device first took this key (unix seconds)
--   confirmed_at         when a relay last brought this very key
--   conflict_generation  a record under the kept generation with another
--                        key came and was refused; NULL once a greater
--                        generation is taken
--
-- msg_pq_key_changes: each time a greater generation replaced a key of
-- another account, for the line «ключ защиты сменился» of its chats.
--
-- Both are the account's: wiped with it (`account::ACCOUNT_TABLES`).

CREATE TABLE IF NOT EXISTS msg_pq_keys (
    pubkey              TEXT PRIMARY KEY NOT NULL,
    generation          INTEGER NOT NULL,
    kem_key             BLOB NOT NULL,
    event_id            TEXT NOT NULL,
    event_created_at    INTEGER NOT NULL,
    first_seen_at       INTEGER NOT NULL,
    confirmed_at        INTEGER NOT NULL,
    conflict_generation INTEGER
);

CREATE TABLE IF NOT EXISTS msg_pq_key_changes (
    id              INTEGER PRIMARY KEY,
    pubkey          TEXT NOT NULL,
    from_generation INTEGER NOT NULL,
    to_generation   INTEGER NOT NULL,
    changed_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS msg_pq_key_changes_of ON msg_pq_key_changes(pubkey, changed_at);
