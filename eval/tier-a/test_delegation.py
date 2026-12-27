"""Offline checks for attribution and timing in the live comparison."""

import json
from pathlib import Path
import runpy
from unittest.mock import Mock
import unittest

PAIRS = runpy.run_path(str(Path(__file__).with_name("delegation.py")))


class DelegationTest(unittest.TestCase):
    def test_intervals_count_concurrent_time_once(self):
        intervals = [(0, 100), (100, 150), (110, 125), (120, 160), (180, 190)]
        self.assertEqual(PAIRS["timing"](intervals), (3, 170))
        self.assertEqual(PAIRS["timing"]([(20, 40), (40, 50)]), (1, 30))
        self.assertEqual(PAIRS["timing"]([]), (0, 0))

    def test_misordered_or_missing_results_are_not_comparable(self):
        fixture = PAIRS["METHOD"]["fixture"]
        calls = [{"id": name, "function": {"name": "agent", "arguments": json.dumps(
            {"agent": "explore", "prompt": "read " + name})}} for name in fixture]
        replies = [{"role": "tool", "tool_call_id": name, "content": value}
                   for name, value in fixture.items()]
        messages = [{"role": "assistant", "tool_calls": calls}]
        output = ", ".join(fixture.values())
        check = PAIRS["check_answers"]
        self.assertTrue(check(messages + replies, output)["correct"])
        self.assertFalse(check(messages + replies[::-1], output)["correct"])
        self.assertFalse(check(messages + replies, "")["correct"])
        self.assertFalse(check([], "")["correct"])

    def test_unpriced_serial_fallback_is_not_parallel_evidence(self):
        names = list(PAIRS["METHOD"]["fixture"])
        def request(name, seq):
            return dict(lane_kind="subagent" if name else "parent", parent_tool_call_id=name,
                        provider_id="codex", model="fixture", effective_reasoning="high",
                        status="reported", prompt_tokens=4, completion_tokens=1, cache_read_input_tokens=0,
                        turn_cost_micros=None, delegated_parent_overlap=0,
                        provider_attempts_json='[{"latency_ms":10}]', created_at_ms=seq * 10)

        messages = [{"role": "assistant", "tool_calls": [
            {"id": name, "function": {"name": "agent", "arguments": json.dumps(
                {"agent": "explore", "prompt": "read " + name})}} for name in names]}]
        messages.extend({"role": "tool", "tool_call_id": name, "content": value}
                        for name, value in PAIRS["METHOD"]["fixture"].items())
        lane_order = [None, *(name for name in names for _ in range(2)), None]
        rows = [request(name, i) for i, name in enumerate(lane_order)]
        db = Mock()
        db.execute.side_effect = lambda sql, _: (
            [(json.dumps(m),) for m in messages] if "context_messages" in sql else rows
        )
        result = dict(session_id=1, status="completed", usage={"total_tokens": 40},
                      output=", ".join(PAIRS["METHOD"]["fixture"].values()))
        evidence = PAIRS["evidence"]
        self.assertTrue(evidence(db, result, 1, 120)["comparable"])
        report = evidence(db, result, 3, 120)
        self.assertFalse(report["comparable"])
        self.assertEqual(report["peak_child_requests"], 1)
        self.assertEqual(report["outside_requests_ms"], 40)
        self.assertIsNone(report["requests"][0]["turn_cost_micros"])
        rows[1]["provider_attempts_json"] = '[{"latency_ms":2},{"latency_ms":8}]'
        self.assertFalse(evidence(db, result, 1, 120)["comparable"])

    def test_only_complete_pairs_enter_latency_summary(self):
        rows = [dict(width=w, comparable=ok, wall_ms=t)
                for w, ok, t in [(1, True, 50), (3, True, 40), (3, False, 2), (1, True, 10)]]
        report = PAIRS["summary"](rows)
        self.assertEqual(report["comparable_pairs"], 1)
        self.assertEqual(report["median_parallel_ms"], 40)
        self.assertEqual(report["best_serial_ms"], 50)
        self.assertIsNone(PAIRS["summary"](rows[2:])["best_serial_ms"])


if __name__ == "__main__":
    unittest.main()
