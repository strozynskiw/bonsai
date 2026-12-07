#!/usr/bin/env python3
"""Exercise local installer paths without touching the user's installation."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]


class DesktopInstallTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "local bin"
        self.data = self.root / "xdg data"
        self.env = {
            **os.environ,
            "HOME": str(self.root / "home"),
            "BONSAI_INSTALL_DIR": str(self.bin),
            "BONSAI_APP_DIR": str(self.root / "Applications"),
            "XDG_DATA_HOME": str(self.data),
        }
        Path(self.env["HOME"]).mkdir()
        self.image = self.root / "fake.AppImage"
        self.image.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$BONSAI_TEST_ARGS"\n')
        self.image.chmod(0o755)

    def install(self, function, source):
        subprocess.run(
            ["bash", "-c", 'source "$1/scripts/desktop.sh"; "$2" "$3"',
             "installer-test", str(REPO), function, str(source)],
            env=self.env, check=True, capture_output=True, text=True,
        )

    def test_cli_upgrade_keeps_the_previous_binary(self):
        self.bin.mkdir()
        (self.bin / "bonsai").write_text("previous binary")
        (self.bin / "bonsai").chmod(0o755)
        cli = self.root / "cli"
        cli.write_text('#!/bin/sh\necho "bonsai 0.0.0"\n')
        self.install("install_cli", cli)
        self.assertEqual((self.bin / "bonsai.previous").read_text(), "previous binary")
        self.assertEqual((self.bin / "bonsai").read_text(), cli.read_text())
        self.assertTrue(os.access(self.bin / "bonsai", os.X_OK))

    def test_linux_install_registers_a_user_application(self):
        self.install("install_linux_app", self.image)
        self.assertEqual((self.bin / "bonsai-desktop").read_bytes(), self.image.read_bytes())
        self.assertTrue(os.access(self.bin / "bonsai-desktop", os.X_OK))
        entry = self.data / "applications/dev.bonsai.desktop.desktop"
        self.assertTrue(entry.is_file())
        self.assertTrue((self.data / "icons/hicolor/128x128/apps/dev.bonsai.desktop.png").is_file())
        if shutil.which("desktop-file-validate"):
            subprocess.run(["desktop-file-validate", str(entry)], check=True)

    def test_relative_xdg_data_home_uses_the_standard_fallback(self):
        self.env["XDG_DATA_HOME"] = "relative-path"
        self.install("install_linux_app", self.image)
        entry = Path(self.env["HOME"]) / ".local/share/applications/dev.bonsai.desktop.desktop"
        self.assertTrue(entry.is_file())

    @unittest.skipUnless(sys.platform.startswith("linux") and shutil.which("gio"), "needs Linux GIO")
    def test_linux_launcher_preserves_quoted_paths_and_folder_arguments(self):
        self.bin = self.root / 'space $dollar `tick` "quote" \\slash %percent'
        self.env["BONSAI_INSTALL_DIR"] = str(self.bin)
        self.env["BONSAI_TEST_ARGS"] = str(self.root / "arguments")
        self.install("install_linux_app", self.image)
        folder = self.root / "folder with spaces"
        folder.mkdir()
        entry = self.data / "applications/dev.bonsai.desktop.desktop"
        launch = subprocess.run(["gio", "launch", str(entry), str(folder)], env=self.env,
                                capture_output=True, text=True)
        self.assertEqual(launch.returncode, 0, launch.stderr + launch.stdout)
        import time
        for _ in range(50):
            if Path(self.env["BONSAI_TEST_ARGS"]).exists():
                break
            time.sleep(0.1)
        self.assertEqual(Path(self.env["BONSAI_TEST_ARGS"]).read_text(), str(folder) + "\n")

    @unittest.skipUnless(sys.platform == "darwin", "needs macOS bundle tools")
    def test_mac_upgrade_stages_the_bundle_and_keeps_a_previous_copy(self):
        app = self.root / "source.app"
        app.mkdir()
        (app / "build").write_text("first")
        self.install("install_mac_app", app)
        (app / "build").write_text("second")
        self.install("install_mac_app", app)
        destination = Path(self.env["BONSAI_APP_DIR"])
        self.assertEqual((destination / "Bonsai.app/build").read_text(), "second")
        self.assertEqual((destination / "Bonsai.previous.app/build").read_text(), "first")
        self.assertFalse(list(destination.glob(".bonsai-install.*")))


if __name__ == "__main__":
    unittest.main()
