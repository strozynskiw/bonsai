"""Regression cases for the three-scope delegation benchmark."""

import json
import unittest
from unittest.mock import Mock

from eval.parallel_delegation import FACTS, Trial, evidence, grade, peak_overlap, plan_widths


def sample(width, ms, tokens):
    return {
        "width": width,
        "planned_widths": [3],
        "peak_overlap": width,
        "wall_ms": ms,
        "total_tokens": tokens,
        "parent_rereads": 0,
        "completion_order": list(FACTS) if width == 1 else list(reversed(FACTS)),
        "result_order": list(FACTS),
    }


class ParallelDelegationTests(unittest.TestCase):
    def test_adjacent_requests_are_serial_even_with_one_plan(self):
        plan = "planned tool-call batches tool_calls=3 batches=1 widths=\x1b[2m[3]\x1b[0m"
        self.assertEqual(plan_widths(plan), [3])
        self.assertEqual(peak_overlap([(0, 3), (3, 5), (5, 6)]), 1)
        self.assertEqual(peak_overlap([(0, 3), (2, 5), (5, 6)]), 2)
        with self.assertRaises(ValueError):
            plan_widths("planned tool-call batches tool_calls=1 batches=1 widths=[1]")

    def test_thresholds_use_fastest_and_cheapest_serial_runs(self):
        trials = [
            sample(1, 100, 120), sample(3, 80, 110),
            sample(3, 60, 125), sample(1, 140, 100),
        ]
        self.assertTrue(grade(trials)["passed"])
        trials[1]["wall_ms"] += 1
        trials[2]["total_tokens"] += 1
        report = grade(trials)
        self.assertFalse(report["passed"])
        self.assertFalse(report["checks"]["wall_time"])
        self.assertFalse(report["checks"]["token_cost"])

    def test_one_bad_trial_cannot_hide_behind_faster_siblings(self):
        for field, value in [
            ("planned_widths", [1, 1, 1]),
            ("peak_overlap", 1),
            ("parent_rereads", 1),
            ("completion_order", list(FACTS)),
            ("result_order", list(reversed(FACTS))),
        ]:
            with self.subTest(field=field):
                bad = sample(3, 50, 100)
                bad[field] = value
                trials = [sample(1, 100, 100), bad, sample(3, 50, 100), sample(1, 100, 100)]
                self.assertFalse(grade(trials)["passed"])

    def test_provider_rejects_missing_read_bytes_and_scrambled_parent_results(self):
        trial = Trial()
        with self.assertRaises(ValueError):
            trial.child("cache", ["Error: file not found"])
        with self.assertRaises(ValueError):
            trial.parent(list(reversed(FACTS.values())))

    def test_correct_total_cannot_hide_misattributed_child_tokens(self):
        trial = Trial()
        calls = [{"id": s, "function": {"name": "agent"}} for s in FACTS]
        messages = [{"role": "assistant", "tool_calls": calls}]
        messages.extend(
            {"role": "tool", "tool_call_id": s, "content": fact} for s, fact in FACTS.items()
        )
        rows = []
        for i, lane in enumerate(trial.charges, 1):
            trial.charges[lane] = [(i, 1), (i, 1)]
            kind, parent_id = ("parent", None) if lane == "parent" else ("subagent", lane)
            for finish in ["tool_calls", "stop"]:
                rows.append((kind, lane, parent_id, "reported", finish, i, 1, 0))
        db = Mock()
        db.execute.side_effect = lambda sql, _: (
            [(json.dumps(m),) for m in messages] if "context_messages" in sql else rows
        )
        result = {"session_id": 1, "usage": {"total_tokens": 28}}
        self.assertEqual(evidence(db, result, trial)["total_tokens"], 28)
        trial.charges["cache"], trial.charges["retry"] = trial.charges["retry"], trial.charges["cache"]
        with self.assertRaisesRegex(ValueError, "stored usage"):
            evidence(db, result, trial)


if __name__ == "__main__":
    unittest.main()
