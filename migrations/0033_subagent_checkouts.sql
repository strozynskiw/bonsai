-- The worktree one subagent worked in: who ran there, how far its setup got,
-- and how it ended. Its files and commits are the recovery point's.
CREATE TABLE subagent_checkouts (
    recovery_id TEXT PRIMARY KEY NOT NULL REFERENCES recovery_points(id) ON DELETE CASCADE,
    session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    batch_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    agent TEXT NOT NULL,
    needs_json TEXT NOT NULL,
    slot INTEGER NOT NULL CHECK (slot > 0),
    setup TEXT NOT NULL CHECK (setup IN ('none', 'incomplete', 'ready', 'failed')),
    setup_error TEXT,
    outcome TEXT CHECK (outcome IN ('succeeded', 'failed', 'cancelled')),
    checks_json TEXT NOT NULL DEFAULT '[]',
    prompt_tokens INTEGER,
    completion_tokens INTEGER,
    cost_micros INTEGER
);

CREATE INDEX idx_subagent_checkouts_session ON subagent_checkouts(session_id);
