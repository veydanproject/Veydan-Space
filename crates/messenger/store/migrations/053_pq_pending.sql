-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- Hybrid gift wraps this device could not open (internal/messenger-wire.md
-- §0, «Отложенные обёртки»; internal/pq-plan.md §3, «Устройство без pqs»):
-- a wrap to me whose outer layer is the hybrid one (ML-KEM-768 beside the
-- npub) came while this device held no post-quantum secret of the account,
-- or a secret that does not open it. The wrap is kept as it came and goes
-- through the ingress again when the secret changes; once opened, or
-- refused for good, its row is gone and the event is in `msg_events_raw`
-- as any other. Who sealed it is not known until then, with one exception:
-- a wrap this device made itself for its own account while it could not
-- open what is sealed to that account's key (its own copy of a message,
-- a note to its other devices) is named here when it is made (`mine`),
-- before any relay brings it back, so that it is told from what others
-- sent: not counted among what waits, held to bounds of its own.
--
--   seq          the order the wraps came in: they are tried in it, and the
--                oldest go first when the table is over its bounds
--   event_id     the id of the wrap (one row per wrap)
--   created_at   `created_at` of the wrap, for the reconciliation with the
--                relays (the relay is not asked for it again)
--   received_at  when this device took it (unix seconds); a row older than
--                the bound of `messenger_store::pq_pending` is dropped
--   expires_at   the NIP-40 expiration on the outside of the wrap, if any:
--                past it the wrap is worth nothing and is dropped
--   bytes        the size of `raw_json`
--   tried        what names the key that did not open it (generation and a
--                hash of the public key); NULL: no key was held. A wrap is
--                not tried twice with the same key
--   source_json  where it came from, as in `msg_events_raw`
--   raw_json     the event; empty for a wrap of this device (`mine`) no
--                relay brought back yet
--   mine         1: this device made the wrap
--
-- The account's: wiped with it (`account::ACCOUNT_TABLES`).

CREATE TABLE IF NOT EXISTS msg_pq_pending (
    seq         INTEGER PRIMARY KEY,
    event_id    TEXT NOT NULL UNIQUE,
    created_at  INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    expires_at  INTEGER,
    bytes       INTEGER NOT NULL,
    tried       TEXT,
    source_json TEXT NOT NULL,
    raw_json    TEXT NOT NULL,
    mine        INTEGER NOT NULL DEFAULT 0
);
