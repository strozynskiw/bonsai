"""Check the read-only approval report with synthetic, overlapping intervals."""

import sqlite3
import unittest
from pathlib import Path


class ApprovalWaitTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
            CREATE TABLE task_runs(id PRIMARY KEY, wall_ms, wait_ms, ended_at_ms);
            CREATE TABLE task_run_timings(task_run_id, category, lane,
                summed_ms, interval_count, open_count, recovered_count);
            CREATE TABLE authorization_decisions(autonomy_level, risk_tier, reason, decision);
            INSERT INTO authorization_decisions VALUES ('balanced', 'read', 'user private text', 'deny');
        """)

    def report(self):
        sql = Path(__file__).with_name("approval_waits.sql").read_text()
        rows = []
        statement = ""
        for line in sql.splitlines(keepends=True):
            statement += line
            if sqlite3.complete_statement(statement):
                rows.extend(dict(row) for row in self.db.execute(statement))
                statement = ""
        self.assertEqual(self.db.execute("PRAGMA query_only").fetchone()[0], 1)
        self.assertNotIn("private text", str(rows))
        prompts, clock, decisions = rows
        self.assertEqual(decisions["refused"], 1)
        return prompts, clock

    def test_overlapping_prompts_share_one_run_clock(self):
        self.db.executescript("""
            INSERT INTO task_runs VALUES (1, 14000, 12000, 14000), (2, 26000, 0, 40000);
            INSERT INTO task_run_timings VALUES
                (1, 'child_active', 'child', 14000, 1, 0, 0),
                (1, 'permission_wait', 'parent', 7000, 1, 0, 0),
                (1, 'permission_wait', 'child', 8000, 1, 0, 0),
                (1, 'user_wait', 'parent', 2000, 1, 0, 0);
        """)
        prompts, clock = self.report()
        self.assertEqual(prompts["prompts"], 2)
        self.assertEqual(prompts["runs"], 1)
        self.assertEqual(prompts["mean_seconds_per_prompt"], 7.5)
        self.assertEqual(prompts["slowest_run_mean_seconds"], 7.5)
        self.assertEqual(prompts["summed_permission_seconds"], 15.0)
        self.assertEqual(clock["timed_runs"], 2)
        self.assertEqual(clock["all_wait_seconds"], 12.0)
        self.assertEqual(clock["all_wait_percent_of_wall"], 30.0)

    def test_missing_and_partial_clocks_are_not_zero_wait(self):
        self.db.executescript("""
            INSERT INTO task_runs VALUES
                (1, NULL, NULL, 4000), (2, 0, 0, 4000), (3, 4000, 3000, NULL),
                (4, 4000, 3000, 8000), (5, 4000, 3000, 9000), (6, 4000, NULL, 12000);
            INSERT INTO task_run_timings VALUES
                (4, 'permission_wait', 'parent', 0, 0, 1, 0),
                (5, 'child_wait', 'child', 0, 0, 0, 1);
        """)
        prompts, clock = self.report()
        self.assertEqual(prompts["prompts"], 0)
        self.assertIsNone(prompts["mean_seconds_per_prompt"])
        self.assertEqual(clock["timed_runs"], 0)
        self.assertEqual(clock["excluded_runs"], 6)
        self.assertIsNone(clock["all_wait_percent_of_wall"])

    def test_no_prompts_with_a_known_clock(self):
        self.db.execute("INSERT INTO task_runs VALUES (1, 700, 0, 700)")
        prompts, clock = self.report()
        self.assertEqual(prompts["prompts"], 0)
        self.assertEqual(clock["all_wait_percent_of_wall"], 0.0)


if __name__ == "__main__":
    unittest.main()
