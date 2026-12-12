-- SPDX-FileCopyrightText: 2026 Veydan Project
-- SPDX-License-Identifier: AGPL-3.0-only
-- Additional terms of the licence (its section 7): NOTICE.md
--
-- What a file of a chat or a group became on the servers, by the hash and
-- the size of the file (messenger-media `reuse`): the same file sent again
-- goes as a new message of the chunks the servers hold, not as a second
-- upload, as the channels of communities do (`cm_known_files`).
--
-- `descriptor_json`: the descriptor of the file without what its message
-- said (`reuse::known_form`: no words, album, preview nor name). It holds
-- the key of the file, as `msg_messages.media_json` of the same database
-- does. `stored_at`: when its chunks went up (unix seconds); for a file
-- fetched from another's message, the time of that message. `mine`: it
-- went up from here (1), or was fetched (0): a file lives by the retention
-- of the account that put it up, and only mine is known. Rows older than
-- the longest window of reuse (a week) go as a new one is put.

CREATE TABLE IF NOT EXISTS msg_known_files (
    sha256          TEXT NOT NULL,
    size            INTEGER NOT NULL,
    descriptor_json TEXT NOT NULL,
    stored_at       INTEGER NOT NULL,
    mine            INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (sha256, size)
);
CREATE INDEX IF NOT EXISTS msg_known_files_size ON msg_known_files (size);
