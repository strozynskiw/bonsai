"""Offline regression tests for run.py. Run with python3 -I eval/tier-a/test_run.py."""

import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

RUN = Path(__file__).with_name("run.py")
TIER_A = runpy.run_path(str(RUN))


class TierATest(unittest.TestCase):
    def test_partial_cost_is_not_a_zero_cost_run(self):
        def row(cost):
            return dict(cost_micros=cost, elapsed_s=1, tool_calls=1, prompt_tokens=50, **{"pass": True})

        summary = TIER_A["summarize"]([row(10), row(None)])
        self.assertIsNone(summary["cost_usd"])
        self.assertIsNone(summary["cost_per_pass"])
        self.assertEqual(TIER_A["summarize"]([row(0)])["cost_usd"], 0)

    def test_effort_ledger_must_stay_inside_the_original_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            home = root / "home"
            home.mkdir()
            outside = root / "elsewhere"
            outside.mkdir()
            (outside / "bonsai.db").write_bytes(b"must not be opened")
            (home / ".bonsai").symlink_to(outside, target_is_directory=True)
            self.assertEqual(TIER_A["parent_efforts"](home, 2), [])

    def test_codex_launch_uses_isolated_state_and_no_api_keys(self):
        with tempfile.TemporaryDirectory() as tmp:
            launcher = Path(tmp) / "bonsai"
            launcher.write_text('''#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys, tomllib
assert not any(k.endswith("_API_KEY") for k in os.environ)
assert "CODEX_HOME" not in os.environ
state = pathlib.Path(os.environ["BONSAI_HOME"])
assert state.parent == pathlib.Path.home()
assert os.environ["BONSAI_PROVIDER"] == "codex"
if "--prompt-budget" in sys.argv:
    print('{"total_tokens": 1200}')
    sys.exit(0)
assert "--yolo" not in sys.argv
assert sys.argv[sys.argv.index("--autonomy") + 1] == "balanced"
checks = tomllib.loads((state / "config.toml").read_text())["verification"]
assert checks == {"after_edit": "on", "test": ["python3 -m unittest"]}
db = sqlite3.connect(state / "bonsai.db")
db.execute("CREATE TABLE usage_turns (session_id, seq, lane_kind, effective_reasoning)")
db.executemany("INSERT INTO usage_turns VALUES (?, ?, ?, ?)", [
    (2, 1, "parent", "high"), (3, 1, "parent", "low"),
    (2, 3, "parent", "medium"), (2, 2, "subagent", "low")])
db.commit()
print(json.dumps(dict(type="tool_started", name="read")))
print(json.dumps(dict(type="final", status="completed", session_id=2, provider="codex", model="openai/fixture",
                      output="apply_discount, 90", usage={"prompt_tokens": 500})))
''')
            launcher.chmod(0o700)
            dest = Path(tmp) / "result.jsonl"
            # /tmp on macOS and some CI scratch roots are symlinks.
            alias = Path(tmp) / "scratch"
            target = Path(tmp).resolve() / "scratch-real"
            target.mkdir()
            alias.symlink_to(target, target_is_directory=True)
            env = dict(os.environ, CODEX_API_KEY="fake", CODEX_HOME="unused", TMPDIR=str(alias))
            command = [sys.executable, "-I", str(RUN), "run", "--bonsai", str(launcher),
                       "--provider", "codex", "--model", "openai/fixture", "--effort", "high",
                       "--task", "mx-readonly-question", "--reps", "1", "--out", str(dest),
                       "--verify-after-edit", "python3 -m unittest"]
            proc = subprocess.run(command, env=env, text=True, capture_output=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            header, result = map(json.loads, dest.read_text().splitlines())
            self.assertNotIn("fake", dest.read_text())
            self.assertEqual(header["prompt_budget"]["total_tokens"], 1200)
            self.assertTrue(result["pass"], result)
            self.assertEqual(result["parent_efforts"], ["high", "medium"])
            self.assertEqual(result["tool_counts"], {"read": 1})
            self.assertIn("cost=-", proc.stdout)

            # A matching answer can be present in a failed or misrouted turn.
            source = launcher.read_text()
            for before, after in [('status="completed"', 'status="failed"'),
                                  ('model="openai/fixture"', 'model="openai/other"'),
                                  ('provider="codex"', 'provider="other"')]:
                with self.subTest(after=after):
                    launcher.write_text(source.replace(before, after))
                    result_file = Path(tmp) / (before.split("=")[0] + ".jsonl")
                    again = [str(result_file) if part == str(dest) else part for part in command]
                    subprocess.run(again, env=env, text=True, capture_output=True, check=True)
                    row = json.loads(result_file.read_text().splitlines()[-1])
                    self.assertTrue(row["grade_pass"] and row["answer_pass"])
                    self.assertFalse(row["pass"])


if __name__ == "__main__":
    unittest.main()
