"""Small synthetic ledger for the offline #248 report."""

import json
import sqlite3
import tempfile
import unittest
from pathlib import Path

from eval.context_usage import read_report, report


class ContextUsageTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE sessions(id, kind);
            INSERT INTO sessions VALUES (1, 'task'), (2, 'provider_probe');
            CREATE TABLE compaction_events(session_id, occurred_at_ms, repack_reason,
                before_tokens, after_tokens, summary_available, prefix_hash_before,
                prefix_hash_after);
            INSERT INTO compaction_events VALUES
                (1, 25, 'automatic-compaction', 100, 40, 1, 'secret', 'new'),
                (2, 25, 'automatic-compaction', 100, 40, 1, 'secret', 'new');
            CREATE TABLE usage_turns(session_id, seq, created_at_ms, lane_kind,
                rewrite_kind, provider_id, model, cache_route_fingerprint, status,
                turn_cost_micros, no_cache_cost_micros, provider_attempts_json);
        """)
        self.turn(10, 90)
        self.turn(20, 0, "compaction", "compaction")
        self.turn(30, 0, "parent", "compaction")
        self.turn(40, 45, inputs=50)

    def turn(self, at, reads, lane="parent", rewrite="none", inputs=100, cost=100):
        attempts = [{"outcome": "failed", "cache_read_input_tokens": 99},
                    {"outcome": "completed", "cache_read_input_tokens": reads,
                     "cache_measured_input_tokens": inputs}]
        self.db.execute("""
            INSERT INTO usage_turns VALUES (1, ?, ?, ?, ?, 'secret', 'secret',
                'secret', 'reported', ?, 200, ?)
        """, (at, at, lane, rewrite, cost, json.dumps(attempts)))

    def test_scopes_and_weighting(self):
        self.turn(50, None, "compaction", cost=None)
        result = report(self.db)
        self.assertNotIn("secret", json.dumps(result))
        self.assertEqual(result["task_sessions"], 1)
        self.assertEqual(result["automatic"]["events"], 1)
        self.assertEqual(result["parent"]["read_pct"], 54)
        self.assertEqual(result["matched"]["first"]["zero_reads"], 1)
        self.assertEqual(result["matched"]["higher_on_second"], 1)
        self.assertEqual(result["summaries_between_before_and_matched_event"]["turns"], 1)
        self.assertEqual(result["hidden_summaries"]["usd"], 0.0001)
        self.assertIsNone(result["episode_cards"]["usd"])
        self.assertIsNone(result["episode_cards"]["read_pct"])
        self.assertEqual(result["all_lanes"]["price_pairs"], 4)

    def test_no_skipping_unknowns_or_crossing_routes(self):
        self.turn(50, 90)
        for change in ("cache_route_fingerprint = 'different'", "status = 'interrupted'",
                       "provider_attempts_json = '[]'", "created_at_ms = 25"):
            with self.subTest(change=change):
                self.db.execute("SAVEPOINT scenario")
                self.db.execute(f"UPDATE usage_turns SET {change} WHERE seq = 30")
                self.assertEqual(report(self.db)["matched"]["events"], 0)
                self.db.execute("ROLLBACK TO scenario")
                self.db.execute("RELEASE scenario")

    def test_intervening_manual_event_invalidates_window(self):
        self.db.execute("""
            INSERT INTO compaction_events VALUES (1, 35, 'manual-compaction',
                50, 20, 1, NULL, NULL)
        """)
        self.assertEqual(report(self.db)["matched"]["events"], 0)

    def test_missing_database_is_never_created(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "missing.db"
            with self.assertRaises(sqlite3.OperationalError):
                read_report(path)
            self.assertFalse(path.exists())
