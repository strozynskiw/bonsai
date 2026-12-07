-- The built-in agent a session runs, for surfaces that keep it with the
-- session: `bonsai serve` switches a session to the read-only plan agent
-- (POST /sessions/{id}/mode) and must load it back in that mode, or a reload
-- (a model switch, landing, a full slot) would quietly hand the planner's
-- conversation to the coding agent. The TUI keeps its own view state and
-- does not read this column.
ALTER TABLE sessions ADD COLUMN agent_mode TEXT NOT NULL DEFAULT 'coding'
  CHECK (agent_mode IN ('coding', 'planning'));
