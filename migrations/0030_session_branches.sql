-- The branch a session last committed to, and the pull request opened from it.
CREATE TABLE session_branches (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    pull_request_url TEXT,
    updated_at_ms INTEGER NOT NULL
);
