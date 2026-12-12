-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- Files no server holds any more (messenger-media `err.gone`, status
-- `gone` of `msg_transfers`): a server keeps a file for a while after its
-- last download, and old history outlives it. A download that ended so
-- before this build failed as `err.not_found`, was started again by itself
-- up to three times and stayed in the list of transfers for good.
--
-- Such a download is gone from now on: out of the list, never started by
-- itself; the user's own download still asks again. Its message carries
-- the mark `gone` (`messenger_dm::media::FIELD_GONE`), which only this
-- device writes and nothing sends, so the bubble says the file is gone
-- without a look at the transfer. A message whose file is here (a
-- `local_path`) is left as it is.
--
-- The messages first: they are found by the rows as they are now. Fields
-- that are no JSON object are left alone (the CASE reads them only once
-- they are known to be one).

UPDATE msg_messages
   SET media_json = json_set(media_json, '$.gone', json('true'))
 WHERE id IN (SELECT message_id FROM msg_transfers
               WHERE direction = 'down' AND status = 'failed' AND failure_reason = 'err.not_found'
                 AND message_id IS NOT NULL)
   AND CASE WHEN json_valid(media_json)
            THEN json_type(media_json) = 'object' AND json_extract(media_json, '$.local_path') IS NULL
            ELSE 0 END;

UPDATE msg_transfers
   SET status = 'gone', failure_reason = 'err.gone'
 WHERE direction = 'down' AND status = 'failed' AND failure_reason = 'err.not_found';
