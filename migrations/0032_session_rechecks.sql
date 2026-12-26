-- What a session's checks came to on a clean copy of the commit it delivered.
CREATE TABLE session_rechecks (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    commit_id TEXT NOT NULL,
    checks_json TEXT NOT NULL,
    finished_at_ms INTEGER NOT NULL
);
