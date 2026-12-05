CREATE TABLE turn_checkpoints (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    workspace TEXT NOT NULL,
    transcript_position INTEGER NOT NULL,
    prompt TEXT NOT NULL,
    conversation BLOB NOT NULL,
    workspace_journal BLOB
);

CREATE INDEX turn_checkpoints_session ON turn_checkpoints(session_id, id DESC);
