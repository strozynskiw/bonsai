-- Conversation ancestry is independent of task lanes and Git branches.
-- Checkpoints age out. Keep the historical boundary and the effective
-- provider routing key even when the parent is later forgotten.
CREATE TABLE session_forks (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    parent_id INTEGER REFERENCES sessions(id) ON DELETE SET NULL,
    checkpoint_id INTEGER NOT NULL,
    cache_key TEXT NOT NULL,
    CHECK (parent_id IS NULL OR parent_id <> session_id)
);
CREATE INDEX idx_session_forks_parent ON session_forks(parent_id);
CREATE INDEX idx_recovery_points_session ON recovery_points(session_id, created_at_ms DESC);
