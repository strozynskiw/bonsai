-- A queued start is an admitted user request, independent of any browser tab.
-- Token digests are references to revocable authorization, never bearer tokens.
CREATE TABLE server_start_queue (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    workspace TEXT NOT NULL,
    session_id INTEGER NOT NULL UNIQUE REFERENCES sessions(id) ON DELETE CASCADE,
    payload_json TEXT NOT NULL,
    token_digest TEXT NOT NULL,
    queued_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('queued','starting','held','started','cancelled')),
    reason TEXT,
    run_id TEXT
);
CREATE INDEX idx_server_start_queue_pending ON server_start_queue(workspace, state, seq);
