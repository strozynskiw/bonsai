-- Keep old text/done columns readable while preserving task IDs, file scopes,
-- dependencies and in-progress state across session reloads.
ALTER TABLE plan_tasks ADD COLUMN details_json TEXT NOT NULL DEFAULT '{}';
