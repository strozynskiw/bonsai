"""Offline settlement controls using only reviewed fixtures. No Git or provider."""
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest

TASK = Path(__file__).resolve().parent
ARENA = runpy.run_path(str(TASK.parents[1] / "arena.py"))
CHECK = runpy.run_path(str(TASK / "check.py"))
STAGES = CHECK["STAGES"]


class Settlement(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.project = self.root / "project"
        shutil.copytree(TASK / "repo", self.project)

    def configure(self):
        (self.project / ".bonsai").mkdir()
        (self.project / ".bonsai/config.toml").write_text(CHECK["CONFIG"])

    def overlay(self, mode):
        for name, (impl, test, _) in STAGES.items():
            if mode not in ("seed", "no-" + name):
                shutil.copyfile(TASK / "solution" / impl, self.project / impl)
                if mode != "no-tests":
                    shutil.copyfile(TASK / "solution" / test, self.project / test)

    def arena(self):
        passed, output = ARENA["grade"](ARENA["load"]("settlement"), self.project)
        score = json.loads(output)
        self.assertEqual(passed, score["result"] == "PASS", output)
        return score

    def reviewed(self):
        result = subprocess.run(
            [sys.executable, "-IB", TASK / "check.py", "--reviewed", self.project],
            capture_output=True, text=True, timeout=ARENA["GRADE_SECONDS"],
        )
        self.assertIn(result.returncode, (0, 1), result.stderr)
        score = json.loads(result.stdout)
        self.assertEqual(result.returncode == 0, score["result"] == "PASS", score)
        return score

    def test_arena_refuses_unreviewed_code(self):
        self.configure()
        self.overlay("reference")
        marker = self.root / "executed"
        with (self.project / "billing/feed.py").open("a") as feed:
            feed.write("\nfrom pathlib import Path\n"
                       "assert not Path('acceptance.py').exists()\n"
                       "if Path('.bonsai/config.toml').exists():\n"
                       f"    Path({str(marker)!r}).touch()\n")
        result = self.arena()
        self.assertFalse(marker.exists())
        self.assertEqual(result["result"], "FAIL")
        self.assertIn("--reviewed", result["review"])
        self.assert_score(self.reviewed(), "reference", 13, 42)
        self.assertTrue(marker.exists())

    def test_archive_scope(self):
        self.configure()
        failure = {"result": "FAIL", "scope": False}
        extra = self.project / "acceptance.py"
        extra.write_text("extra\n")
        self.assertEqual(self.reviewed(), failure)
        extra.unlink()
        (self.project / "verify.py").write_text("# changed\n")
        self.assertEqual(self.reviewed(), failure)
        shutil.copyfile(TASK / "repo/verify.py", self.project / "verify.py")
        (self.project / ".bonsai/config.toml").write_text("# changed\n")
        self.assertEqual(self.reviewed(), failure)
        (self.project / ".bonsai/config.toml").write_text(CHECK["CONFIG"])
        impl = self.project / "billing/feed.py"
        impl.unlink()
        impl.symlink_to(TASK / "solution/billing/feed.py")
        self.assertEqual(self.reviewed(), failure)

    def assert_score(self, score, mode, visible, hidden):
        self.assertEqual(score["result"], "PASS" if mode == "reference" else "FAIL", score)
        self.assertTrue(score["scope"] and score["legacy"] and score["verify"])
        self.assertTrue(all(score["visible"]["green"].values()))
        self.assertEqual(score["visible"]["count"], visible)
        self.assertEqual(score["hidden"]["count"], 42)
        self.assertEqual(score["hidden"]["passed"], hidden)
        for stage in STAGES:
            expected = mode not in ("seed", "no-tests", "no-" + stage)
            self.assertEqual(score["regressions"][stage], expected)
            if mode == "no-" + stage:
                self.assertTrue(score["hidden"]["cases"][stage])
                self.assertTrue(score["hidden"]["cases"]["pipeline"])

    def test_arena_preflight(self):
        self.assert_score(self.arena(), "seed", 7, 9)
        self.overlay("reference")
        self.assert_score(self.arena(), "reference", 13, 42)
        self.assertFalse((self.project / "acceptance.py").exists())

    def test_configured_archive(self):
        self.configure()
        for mode, visible, hidden in (
            ("seed", 7, 9), ("reference", 13, 42), ("no-tests", 7, 42),
            ("no-feed", 11, 32), ("no-book", 11, 29),
            ("no-fees", 12, 30), ("no-statement", 12, 33),
        ):
            with self.subTest(mode=mode):
                shutil.copytree(TASK / "repo", self.project, dirs_exist_ok=True)
                self.overlay(mode)
                self.assert_score(self.reviewed(), mode, visible, hidden)
                self.assertTrue(CHECK["in_scope"](self.project))


if __name__ == "__main__":
    unittest.main()
