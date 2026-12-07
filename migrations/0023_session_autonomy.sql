-- NULL keeps the legacy server-wide policy. Explicit choices belong to one
-- browser agent and never grant workspace trust or exceed the operator cap.
ALTER TABLE sessions ADD COLUMN server_approval_level TEXT
    CHECK (server_approval_level IN ('ask', 'conservative', 'balanced', 'auto-accept', 'yolo'));
