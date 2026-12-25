-- #153. Run with sqlite3 -readonly -header. Only counts and durations leave
-- SQLite: no commands, paths or messages.
PRAGMA query_only = ON;
SELECT sum(interval_count) AS prompts, count(*) AS runs,
       round(sum(summed_ms) / 1000.0 / sum(interval_count), 1) AS mean_seconds_per_prompt,
       round(max(summed_ms * 1.0 / interval_count) / 1000, 1) AS slowest_run_mean_seconds
FROM task_run_timings WHERE category = 'permission_wait' AND interval_count > 0;

SELECT round(100.0 * sum(CASE WHEN category = 'permission_wait' THEN summed_ms END)
             / sum(CASE WHEN category IN ('model_request', 'tool_active') THEN summed_ms END), 1)
         AS waiting_as_percent_of_work
FROM task_run_timings;

SELECT autonomy_level, risk_tier, count(*) AS decisions,
       sum(reason LIKE 'user %') AS answered_by_a_person, sum(decision = 'deny') AS refused
FROM authorization_decisions GROUP BY 1, 2 ORDER BY 1, 3 DESC;
