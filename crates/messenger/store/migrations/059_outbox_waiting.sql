-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- The messages whose status still waits for the outbox.
-- `messenger_store::messages::sync_outbox_status` turns the state
-- of a row of `msg_outbox` into the status of its message after every
-- batch of the pump; it was read through every published row of the
-- outbox, one look-up of the messages each, so it grew with everything
-- ever sent. It is read from this index now: the messages shown as
-- waiting or not sent that name a row of the outbox, a few, however long
-- the history. Nothing else changes.

CREATE INDEX IF NOT EXISTS msg_messages_waiting ON msg_messages(outbox_local_id)
    WHERE status IN ('queued', 'failed') AND outbox_local_id IS NOT NULL;
