-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- The checks of the safety code of a pair (internal/messenger-wire.md §3,
-- «Код безопасности»; internal/pq-plan.md §7а): my word that the code I
-- share with a person matched theirs, one row per person.
--
--   peer   hex of the person
--   mark   hex SHA-256 of `d` of the code checked (`veydan_pq::SafetyCode::mark`);
--          `` — the check taken back (kept, so that the taking back
--          reaches my other devices and an older check does not return)
--   at     when it was made, my clock (unix seconds): of two rows of a
--          person the greater `at` stands, and of one `at` the greater mark
--          (`messenger_store::pq_verified::merge`)
--
-- A check stands while its mark is the mark of the code of now: a key of
-- either side that changes makes another code, and the check is «lost» by
-- itself, nothing written. The rows travel to my devices in the header of
-- the snapshot of relations (`pq_verified`, the newest 100). Of the
-- account: wiped with it (`account::ACCOUNT_TABLES`).

CREATE TABLE IF NOT EXISTS msg_pq_verified (
    peer TEXT PRIMARY KEY NOT NULL,
    mark TEXT NOT NULL,
    at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS msg_pq_verified_at ON msg_pq_verified(at);
