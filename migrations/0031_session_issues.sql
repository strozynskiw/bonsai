-- The issue a session was started for.
CREATE TABLE session_issues (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    url TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL
);
