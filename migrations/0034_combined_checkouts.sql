-- The checkout that combines this one's result with others of its batch. Set
-- once the result is part of that one, which is then what waits to be applied.
ALTER TABLE subagent_checkouts ADD COLUMN part_of TEXT REFERENCES recovery_points(id) ON DELETE SET NULL;
