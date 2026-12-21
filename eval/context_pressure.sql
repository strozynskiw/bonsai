-- #248. Run with sqlite3 -readonly -header. No message bodies or tool arguments
-- leave SQLite. Only the two declared episode action labels are counted.
PRAGMA query_only = ON;
BEGIN;
SELECT u.rewrite_kind, count(*) AS parent_turns, count(DISTINCT session_id) AS sessions,
       sum(rewrite_saved_tokens > 0) AS positive, sum(rewrite_saved_tokens) AS tokens_reclaimed
FROM usage_turns u JOIN sessions s ON s.id = u.session_id
WHERE s.kind = 'task' AND u.lane_kind = 'parent' AND u.rewrite_kind IN ('episode','gc','compaction')
GROUP BY 1;

SELECT context_window_tokens, count(*) AS parent_turns,
       sum(rewrite_kind = 'gc') AS gc, sum(rewrite_kind = 'episode') AS episode,
       sum(rewrite_kind = 'compaction') AS compaction
FROM usage_turns u JOIN sessions s ON s.id = u.session_id
WHERE s.kind = 'task' AND u.lane_kind = 'parent'
GROUP BY 1 ORDER BY 2 DESC LIMIT 5;

WITH auto AS (
    SELECT DISTINCT session_id FROM compaction_events c JOIN sessions s ON s.id = c.session_id
    WHERE s.kind = 'task' AND repack_reason = 'automatic-compaction'
)
SELECT count(*) AS compacted_sessions,
       sum(NOT EXISTS (SELECT 1 FROM episodes e WHERE e.session_id = auto.session_id
                       AND e.evicted_at_ms IS NOT NULL)) AS without_eviction
FROM auto;

SELECT e.close_reason, count(*) AS closed, count(e.evicted_at_ms) AS evicted,
       sum(e.status = 'restored') AS restored, sum(e.recall_count > 0) AS recalled,
       sum(e.status = 'restored' AND e.recall_count > 0) AS both
FROM episodes e JOIN sessions s ON s.id = e.session_id
WHERE s.kind = 'task' AND e.close_reason <> '' GROUP BY 1;

SELECT count(*) AS calls, sum(t.name = 'recall') AS recalls,
       sum(t.name = 'set_session_title') AS titles, sum(t.name = 'plan_replace_draft') AS drafts
FROM tool_calls t JOIN sessions s ON s.id = t.session_id WHERE s.kind = 'task';

SELECT t.name,
       sum(CASE WHEN json_valid(args_json) THEN json_extract(args_json,'$.episode_action') = 'same_topic' END) AS same_topic,
       sum(CASE WHEN json_valid(args_json) THEN json_extract(args_json,'$.episode_action') = 'new_topic' END) AS new_topic
FROM tool_calls t JOIN sessions s ON s.id = t.session_id
WHERE s.kind = 'task' AND t.name IN ('set_session_title','plan_replace_draft') GROUP BY 1;
COMMIT;
