#!/usr/bin/env python3
"""Install and upgrade Bonsai on Windows from a release signed with a test key.

Adds a folder to the PATH of the current user and removes it again.
"""

import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import winreg


REPO = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
KEY_LINE = 'BONSAI_RELEASE_PUBLIC_KEY="'
BINARY = b""


def openssl(*args):
    # The one that install.sh finds, wherever this version of Git keeps it.
    bash = Path(os.environ["ProgramFiles"], "Git/bin/bash.exe")
    args = [arg.as_posix() if isinstance(arg, Path) else arg for arg in args]
    return subprocess.run([str(bash), "-c", 'openssl "$@"', "openssl", *args],
                          check=True, capture_output=True).stdout


def user_path():
    """The PATH of the user as written in the registry, with its type."""
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment") as key:
        try:
            return winreg.QueryValueEx(key, "Path")
        except FileNotFoundError:
            return None


def set_user_path(value):
    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment", 0, winreg.KEY_SET_VALUE) as key:
        if value is None:
            try:
                winreg.DeleteValue(key, "Path")
            except FileNotFoundError:
                pass
        else:
            winreg.SetValueEx(key, "Path", 0, value[1], value[0])


class WindowsInstallTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.folder = self.root / "my programs"
        self.installed = self.folder / "bonsai.exe"
        self.key = self.root / "key.pem"
        openssl("genpkey", "-algorithm", "ED25519", "-out", self.key)
        public = openssl("pkey", "-in", self.key, "-pubout", "-outform", "DER")[-32:]
        # The real installer, with a test key and local files as downloads.
        lines = (REPO / "install.sh").read_text(encoding="utf-8").split("\n")
        at = [i for i, line in enumerate(lines) if line.startswith(KEY_LINE)]
        self.assertEqual(len(at), 1)
        lines[at[0]] = KEY_LINE + base64.b64encode(public).decode() + '"'
        self.assertEqual(lines[-2:], ['main "$@"', ""])
        lines.insert(-2, 'fetch() { cp "$BONSAI_TEST_FILES/${1##*/}" "$2"; }')
        self.script = self.root / "install.sh"
        self.script.write_bytes("\n".join(lines).encode())
        self.release(BINARY)

    def release(self, binary):
        name = f"bonsai-v9.9.9-{TARGET}.tar.gz"
        program = self.root / "bonsai.exe"
        program.write_bytes(binary)
        with tarfile.open(self.root / name, "w:gz", compresslevel=1) as package:
            package.add(program, arcname="bonsai.exe")
        program.unlink()
        manifest = self.root / "release-manifest.json"
        asset = {
            "archive": name,
            "archive_sha256": hashlib.sha256((self.root / name).read_bytes()).hexdigest(),
            "binary_sha256": hashlib.sha256(binary).hexdigest(),
            "target": TARGET,
        }
        manifest.write_text(json.dumps({"assets": [asset]}, separators=(",", ":")))
        signature = self.root / "signature"
        openssl("pkeyutl", "-sign", "-rawin", "-inkey", self.key, "-in", manifest, "-out", signature)
        (self.root / "release-manifest.json.sig").write_text(
            base64.b64encode(signature.read_bytes()).decode() + "\n", newline="\n")

    def install(self, script=None, **env):
        command = f"Get-Content -Raw '{REPO / 'install.ps1'}' | Invoke-Expression"
        settings = {
            "BONSAI_INSTALL_SCRIPT": str(script or self.script),
            "BONSAI_INSTALL_DIR": str(self.folder),
            "BONSAI_TEST_FILES": self.root.as_posix(),
            "BONSAI_VERSION": "v9.9.9",
            "BONSAI_NO_MODIFY_PATH": "1",
        }
        return subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass",
             "-Command", command],
            env={**os.environ, **settings, **env},
            capture_output=True, text=True, encoding="utf-8", errors="replace",
        )

    def installs(self, **env):
        result = self.install(**env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("verified release signature", result.stderr)
        return result

    def test_a_new_install_runs(self):
        self.installs()
        self.assertEqual(self.installed.read_bytes(), BINARY)
        version = subprocess.run([str(self.installed), "--version"], check=True,
                                 capture_output=True, text=True).stdout
        self.assertRegex(version, r"^bonsai \d+\.\d+\.\d+")

    def test_an_upgrade_replaces_a_running_program(self):
        self.installs()
        running = subprocess.Popen(
            [str(self.installed), "acp"], cwd=self.root,
            env={**os.environ, "USERPROFILE": str(self.root), "BONSAI_HOME": str(self.root / "home")},
            stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            # Windows ignores bytes after the end of a program.
            self.release(BINARY + b"newer")
            self.installs()
            self.assertIsNone(running.poll(), "the old program must still run")
        finally:
            running.kill()
            running.wait()
            running.stdin.close()
        self.assertEqual(self.installed.read_bytes(), BINARY + b"newer")
        subprocess.run([str(self.installed), "--version"], check=True, capture_output=True)

    def test_a_changed_release_is_refused(self):
        self.installs()
        for name in ("release-manifest.json", f"bonsai-v9.9.9-{TARGET}.tar.gz"):
            with self.subTest(name=name):
                self.release(BINARY + b"changed")
                with open(self.root / name, "ab") as file:
                    file.write(b" ")
                result = self.install()
                self.assertNotEqual(result.returncode, 0)
                self.assertRegex(result.stderr, "signature is INVALID|checksum mismatch")
                self.assertEqual(self.installed.read_bytes(), BINARY)

    def test_the_folder_joins_the_path_once_and_keeps_the_rest(self):
        before = user_path()
        self.addCleanup(set_user_path, before)
        set_user_path((r"%SystemRoot%\tools;C:\other", winreg.REG_EXPAND_SZ))
        for _ in range(2):
            self.installs(BONSAI_NO_MODIFY_PATH="")
            self.assertEqual(
                user_path(), (rf"{self.folder};%SystemRoot%\tools;C:\other", winreg.REG_EXPAND_SZ))

    def test_real_downloads_are_verified(self):
        # 0.13.0 has no Windows build, so this ends after the signature check.
        result = self.install(script=REPO / "install.sh", BONSAI_VERSION="v0.13.0")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("verified release signature", result.stderr)
        self.assertIn(f"has no build for {TARGET}", result.stderr)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--binary", type=Path)
    source.add_argument("--archive", type=Path)
    options = parser.parse_args()
    if options.binary:
        BINARY = options.binary.read_bytes()
    else:
        with tarfile.open(options.archive) as package:
            BINARY = package.extractfile("bonsai.exe").read()
    unittest.main(argv=[sys.argv[0], "-v"])
