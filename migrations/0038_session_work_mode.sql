-- NULL follows the saved work mode. An explicit choice belongs to one browser
-- chat, so changing it there leaves the terminal and other chats alone.
ALTER TABLE sessions ADD COLUMN server_work_mode TEXT
    CHECK (server_work_mode IN ('full', 'smol', 'tiny', 'pure'));
