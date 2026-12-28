-- #153. Run with sqlite3 -readonly -header. Only counts and durations leave
-- SQLite: no commands, paths or messages.
PRAGMA query_only = ON;
-- Each closed prompt contributes once, even when two prompts overlap.
-- A run can have timing rows on both the parent and child lanes.
WITH per_run AS (
    SELECT task_run_id, sum(interval_count) AS prompts, sum(summed_ms) AS ms
    FROM task_run_timings
    WHERE category = 'permission_wait' AND interval_count > 0
    GROUP BY task_run_id
)
SELECT coalesce(sum(prompts), 0) AS prompts, count(*) AS runs,
       round(sum(ms) / 1000.0 / sum(prompts), 1) AS mean_seconds_per_prompt,
       round(max(ms * 1.0 / prompts) / 1000, 1) AS slowest_run_mean_seconds,
       round(coalesce(sum(ms), 0) / 1000.0, 1) AS summed_permission_seconds
FROM per_run;

-- Only the run clock accounts for overlaps. It includes every wait reason.
-- Omit runs with unknown durations instead of counting them as zero waits.
WITH timed AS (
    SELECT wall_ms, wait_ms FROM task_runs AS r
    WHERE ended_at_ms IS NOT NULL AND wall_ms > 0 AND wait_ms BETWEEN 0 AND wall_ms
      AND NOT EXISTS (
          SELECT 1 FROM task_run_timings
          WHERE task_run_id = r.id AND (open_count > 0 OR recovered_count > 0)
      )
)
SELECT count(*) AS timed_runs,
       (SELECT count(*) FROM task_runs) - count(*) AS excluded_runs,
       round(sum(wall_ms) / 1000.0, 1) AS wall_seconds,
       round(sum(wait_ms) / 1000.0, 1) AS all_wait_seconds,
       round(100.0 * sum(wait_ms) / sum(wall_ms), 1) AS all_wait_percent_of_wall
FROM timed;

SELECT autonomy_level, risk_tier, count(*) AS decisions,
       sum(reason LIKE 'user %') AS answered_by_a_person, sum(decision = 'deny') AS refused
FROM authorization_decisions GROUP BY 1, 2 ORDER BY 1, 3 DESC;
