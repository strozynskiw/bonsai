"""Offline regression checks for paired Tier A reports."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class CompareTest(unittest.TestCase):
    def compare(self, a, b):
        with tempfile.TemporaryDirectory() as tmp:
            args = []
            for name, results in (("a", a), ("b", b)):
                path = Path(tmp) / name
                rows = [{"task": str(i), "pass": passed, "elapsed_s": 1, "tool_calls": 1,
                         "prompt_tokens": 10, "cost_micros": 0} for i, passed in enumerate(results)]
                path.write_text("".join(json.dumps(r) + "\n" for r in rows))
                args.append(path)
            run = Path(__file__).with_name("run.py")
            return subprocess.check_output([sys.executable, "-I", run, "compare", *args], text=True)

    def test_constant_differences_do_not_prove_noninferiority(self):
        for size in (1, 6):
            with self.subTest(size=size):
                output = self.compare([True] * size, [True] * size)
                self.assertIn("+0.0 pp", output)
                self.assertNotIn("95% CI", output)
                self.assertIn("inconclusive", output)

    def test_variable_differences_still_report_the_interval(self):
        output = self.compare([True] * 40, [True, False] * 20)
        self.assertIn("-50.0 pp", output)
        self.assertIn("95% CI", output)


if __name__ == "__main__":
    unittest.main()
