-- Folders outside the project the user opened for reading in this session, as a
-- JSON list of absolute paths.
ALTER TABLE sessions ADD COLUMN read_folders_json TEXT NOT NULL DEFAULT '[]';
