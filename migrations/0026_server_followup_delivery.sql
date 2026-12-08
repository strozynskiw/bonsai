-- Keep accepted follow-ups visible after a crash without replaying them.
ALTER TABLE server_commands ADD COLUMN followup_index INTEGER
    CHECK (followup_index IS NULL OR followup_index BETWEEN 0 AND 63);
ALTER TABLE server_commands ADD COLUMN followup_delivery TEXT
    CHECK (followup_delivery IS NULL OR followup_delivery IN ('queued', 'delivered', 'interrupted', 'unknown'));
CREATE UNIQUE INDEX server_followup_order
    ON server_commands(session_id, run_id, followup_index)
    WHERE followup_index IS NOT NULL;
