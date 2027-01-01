-- A title the user typed stays. The agent and plans may name only the others.
ALTER TABLE sessions ADD COLUMN title_by_user INTEGER NOT NULL DEFAULT 0
    CHECK (title_by_user IN (0, 1));
