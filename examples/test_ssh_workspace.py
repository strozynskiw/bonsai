"""Linux-side contract of the SSH example. All files and secrets are fixtures."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

LAUNCHER = Path(__file__).with_name("ssh_workspace.py").resolve()


class WorkspaceTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.home = Path(scratch.name)
        self.root = self.home / "project with spaces"
        (self.root / ".git").mkdir(parents=True)
        self.profile = self.home / "workspace.json"
        # Print the exact child environment without launching a provider.
        binary = Path("/usr/bin/env")
        self.config = dict(project=str(self.root), binary=str(binary), port=8101,
                           model="mock-model", sha256=hashlib.sha256(binary.read_bytes()).hexdigest())

    def launch(self, *, reject=False):
        self.profile.write_text(json.dumps(self.config))
        self.profile.chmod(0o600)
        result = subprocess.run(
            [sys.executable, "-I", LAUNCHER, self.profile], cwd=self.home,
            env=dict(HOME=str(self.home), OPENAI_COMPATIBLE_API_KEY="fixture-token",
                     SSH_AUTH_SOCK="unrelated", UNRELATED="do-not-forward",
                     BONSAI_HOME=str(self.home / "unrelated")),
            capture_output=True, text=True, timeout=5,
        )
        self.assertNotIn("fixture-token", result.stderr)
        if reject:
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertEqual(result.stdout, "")
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(line.split("=", 1) for line in result.stdout.splitlines())

    def test_scoped_login(self):
        env = self.launch()
        self.assertEqual(env["OPENAI_COMPATIBLE_API_KEY"], "fixture-token")
        self.assertEqual(env["OPENAI_COMPATIBLE_BASE_URL"], "http://127.0.0.1:8101/v1")
        self.assertEqual(env["BONSAI_DOTENV"], "0")
        self.assertEqual(env["PWD"], str(self.root))
        self.assertNotIn("SSH_AUTH_SOCK", env)
        self.assertNotIn("UNRELATED", env)
        self.assertNotIn("fixture-token", self.profile.read_text())
        self.assertTrue(Path(env["BONSAI_HOME"]).is_relative_to(self.home / ".bonsai-ssh"))

    def test_reuse_tracks_clone_and_build_inputs_but_resume_survives_lock_changes(self):
        lock = self.root / "Cargo.lock"
        lock.write_text("first")
        initial = self.launch()
        self.assertEqual(initial, self.launch())
        lock.write_text("second")
        changed = self.launch()
        self.assertEqual(initial["BONSAI_HOME"], changed["BONSAI_HOME"])
        other = self.home / "second"
        (other / ".git").mkdir(parents=True)
        (other / "Cargo.lock").write_text("second")
        self.config["project"] = str(other)
        separate = self.launch()
        self.assertNotEqual(separate["BONSAI_HOME"], changed["BONSAI_HOME"])
        for name in ("CARGO_HOME", "CARGO_TARGET_DIR"):
            self.assertNotEqual(initial[name], changed[name])
            self.assertNotEqual(separate[name], changed[name])

    def test_no_project_profile_or_links_to_outside_inputs(self):
        self.profile = self.root / "profile"
        self.launch(reject=True)
        self.profile = self.home / "workspace.json"
        (self.root / "Cargo.lock").symlink_to(self.profile)
        self.launch(reject=True)

    def test_refuse_redirected_state(self):
        target = self.home / "other-state"
        target.mkdir(mode=0o700)
        (self.home / ".bonsai-ssh").symlink_to(target)
        self.launch(reject=True)
        self.assertEqual(list(target.iterdir()), [])

    def test_rejects_drift_unsafe_fields_and_wrong_root(self):
        original = self.config
        for change in (dict(sha256="0" * 64), dict(port="9000/v1?key=x"),
                       dict(project="/"), dict(api_key="fixture-token")):
            with self.subTest(change=change):
                self.config = original | change
                self.launch(reject=True)


if __name__ == "__main__":
    unittest.main()
