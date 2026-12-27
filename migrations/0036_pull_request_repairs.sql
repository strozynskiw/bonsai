-- One human-triggered attempt per cause, even across sessions and revisions.
-- Only the fingerprint is retained here, never a job log or review body.
CREATE TABLE pull_request_repairs (
    url TEXT NOT NULL COLLATE NOCASE,
    cause TEXT NOT NULL,
    session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    commit_id TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    PRIMARY KEY (url, cause)
);
