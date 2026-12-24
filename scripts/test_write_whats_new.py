#!/usr/bin/env python3
"""Fixture tests for write-whats-new.py, with a stand-in for bonsai."""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPT = Path(__file__).with_name("write-whats-new.py")
SPEC = importlib.util.spec_from_file_location("write_whats_new", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
WRITER = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = WRITER
SPEC.loader.exec_module(WRITER)

GOOD = {"highlights": [{"title": "Find text in tool output", "detail": "Press / to search."}]}

# Replies with one prepared answer per call and keeps the prompts it was sent.
FAKE_BONSAI = """#!/usr/bin/env python3
import json, pathlib, sys
home = pathlib.Path(__file__).parent
calls = len(list(home.glob("prompt-*")))
(home / f"prompt-{calls}").write_text(sys.stdin.read())
answers = json.loads((home / "answers.json").read_text())
print(json.dumps({"status": "completed", "output": answers[calls]}))
"""


class WriteWhatsNewTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.home = Path(scratch.name)
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.notes = self.repo / "releases.json"
        self.notes.write_text('{"releases": []}\n')
        self.fake = self.home / "bonsai"
        self.fake.write_text(FAKE_BONSAI)
        self.fake.chmod(0o755)
        for patch in (
            mock.patch.object(WRITER, "ROOT", self.repo),
            mock.patch.object(WRITER, "NOTES", self.notes),
            mock.patch.dict(os.environ, {"BONSAI_BIN": str(self.fake)}),
            mock.patch("builtins.print"),
        ):
            patch.start()
            self.addCleanup(patch.stop)
        self.git("init", "--quiet")
        self.commit("feat: first release")
        self.git("tag", "v1.0.0")

    def git(self, *args: str) -> None:
        identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com",
                    "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
        subprocess.run(["git", *identity, *args], cwd=self.repo, check=True, capture_output=True)

    def commit(self, message: str) -> None:
        self.git("commit", "--quiet", "--allow-empty", "-m", message)

    def answers(self, *answers: str) -> None:
        (self.home / "answers.json").write_text(json.dumps(answers))

    def prompts(self) -> list[str]:
        return [path.read_text() for path in sorted(self.home.glob("prompt-*"))]

    def run_writer(self, version: str = "1.1.0", **options: object) -> None:
        WRITER.run(version, **{"check": False, "force": False, "model": None, **options})

    def test_summarizes_only_what_users_may_notice(self) -> None:
        self.commit("feat(tui): find text in a tool tab\n\nPress / to search.\n\n"
                    "Co-Authored-By: Someone <someone@example.com>")
        self.commit("test(tui): cover find")
        self.commit("refactor(storage)!: drop the old database format")
        self.answers("Here you go:\n```json\n" + json.dumps(GOOD) + "\n```")

        self.run_writer()

        [entry] = json.loads(self.notes.read_text())["releases"]
        self.assertEqual(entry["version"], "1.1.0")
        self.assertEqual(entry["highlights"], GOOD["highlights"])
        self.assertRegex(entry["date"], r"^\d{4}-\d{2}-\d{2}$")
        [prompt] = self.prompts()
        self.assertIn("find text in a tool tab", prompt)
        self.assertIn("drop the old database format", prompt)
        for hidden in ("cover find", "first release", "someone@example.com"):
            self.assertNotIn(hidden, prompt)

    def test_a_final_release_covers_its_candidates(self) -> None:
        self.commit("feat: added before the candidate")
        self.git("tag", "v1.1.0-rc.1")
        self.commit("fix: added after the candidate")
        self.git("tag", "v1.1.0")

        commits = WRITER.notable_commits(WRITER.previous_tag("1.1.0"))

        self.assertEqual(len(commits), 2)

    def test_asks_again_when_the_answer_does_not_fit_the_popup(self) -> None:
        self.commit("feat: something new")
        long = {"highlights": [{"title": "x" * 61, "detail": "Fine."}]}
        self.answers(json.dumps(long), json.dumps(GOOD))

        self.run_writer()

        self.assertIn("title is over 60 characters", self.prompts()[1])
        self.assertEqual(len(json.loads(self.notes.read_text())["releases"]), 1)

    def test_a_failed_summary_changes_nothing(self) -> None:
        self.commit("feat: something new")
        before = self.notes.read_text()
        self.answers("no", "still no", "sorry")

        with self.assertRaisesRegex(WRITER.NotesError, "after 3 attempts"):
            self.run_writer()
        self.fake.write_text("#!/bin/sh\necho 'not signed in' >&2\nexit 3\n")
        with self.assertRaisesRegex(WRITER.NotesError, "not signed in"):
            self.run_writer()

        self.assertEqual(self.notes.read_text(), before)

    def test_edited_notes_are_kept_and_checked(self) -> None:
        self.commit("feat: something new")
        with self.assertRaisesRegex(WRITER.NotesError, "has no notes"):
            self.run_writer(check=True)

        entry = {"version": "1.1.0", "date": "2026-12-24", **GOOD}
        self.notes.write_text(json.dumps({"releases": [entry]}))
        self.run_writer(check=True)
        self.run_writer()
        self.assertEqual(self.prompts(), [])

        entry["highlights"] = [{"title": "Bad\u001b[31m", "detail": "Text"}]
        self.notes.write_text(json.dumps({"releases": [entry]}))
        with self.assertRaisesRegex(WRITER.NotesError, "control characters"):
            self.run_writer(check=True)

    def test_a_release_of_internal_work_needs_no_notes(self) -> None:
        self.commit("chore(deps): bump a library")
        self.run_writer(check=True)
        self.run_writer()
        self.assertEqual(json.loads(self.notes.read_text()), {"releases": []})


if __name__ == "__main__":
    unittest.main()
