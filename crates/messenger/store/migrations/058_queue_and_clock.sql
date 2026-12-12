-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- Two fixes of the post-quantum protection (rows 6 and 24 of the review of
-- 2026-12-12; internal/messenger-wire.md §0, «Очередь и новый ключ», and
-- «Отложенные обёртки»).
--
-- `msg_messages.outbox_self_id`: the row of `msg_outbox` that sends my own
-- copy of the message (`outbox_local_id` is the peer's). A copy that waits
-- in the queue under NIP-44 while this device holds the post-quantum key
-- of its receiver by now is sealed anew, hybrid, before it leaves
-- (`messenger_dm::DmService::reseal_queued`), the peer's and mine alike;
-- the link names mine. NULL: none, or queued by a build before it (that
-- copy leaves as it was built).
--
-- `msg_pq_pending.over_at`: when a sweep first found the wrap past its
-- term (its own expiration, or `MAX_AGE_SECS` since the later of when it
-- came and its date), by this device's clock. A wrap goes only when a
-- sweep a day or more after that still finds it so: one reading of a clock
-- that jumped deletes nothing (`messenger_store::pq_pending::prune`).
-- NULL: within its term at the last sweep.

ALTER TABLE msg_messages ADD COLUMN outbox_self_id TEXT;
CREATE INDEX IF NOT EXISTS msg_messages_outbox_self ON msg_messages(outbox_self_id) WHERE outbox_self_id IS NOT NULL;

ALTER TABLE msg_pq_pending ADD COLUMN over_at INTEGER;
