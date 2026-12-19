-- Organizing history must not change lifecycle, task outcome or content recency.
ALTER TABLE sessions ADD COLUMN archived_at_ms INTEGER;
