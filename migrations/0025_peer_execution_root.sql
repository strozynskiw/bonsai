-- Presence metadata belongs to the attached runtime, not to its changing files.
-- Legacy sessions remain unmarked until a runtime records its execution root.
ALTER TABLE sessions ADD COLUMN peer_execution_root TEXT;
