#!/usr/bin/env python3
"""Exercise local installer paths without touching the user's installation."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest


REPO = Path(__file__).resolve().parents[1]


class WindowBoundsTests(unittest.TestCase):
    def test_openbox_frame_must_fit_the_display(self):
        if __package__:
            from .test_linux_desktop import check_window_bounds
        else:
            from test_linux_desktop import check_window_bounds

        def check(x, y, edges="_NET_FRAME_EXTENTS(CARDINAL) = 1, 1, 20, 5"):
            info = f"""
  Absolute upper-left X:  {x}
  Absolute upper-left Y:  {y}
  Relative upper-left X:  1
  Relative upper-left Y:  20
  Width: 1334
  Height: 704
"""
            check_window_bounds(info, edges, "1366 768")

        # A centered 1334x704 client reported as +18+72 by old xdotool.
        check(17, 52)
        check(1, 20)
        check(31, 59)
        for x, y in [(0, 20), (1, 19), (32, 59), (31, 60)]:
            with self.subTest(x=x, y=y), self.assertRaisesRegex(RuntimeError, "does not fit"):
                check(x, y)
        with self.assertRaisesRegex(RuntimeError, "Missing Openbox"):
            check(17, 52, "_NET_FRAME_EXTENTS: not found.")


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
        self.agent = self.root / "agent"
        self.agent.write_text("#!/bin/sh\necho 'bonsai 0.9.0'\n")
        self.agent.chmod(0o755)
        self.private = self.bin.parent / "lib/bonsai-desktop/bonsai-agent"

    def test_unsupported_platform_explains_install_options_without_fetching(self):
        tools = self.root / "tools"
        tools.mkdir()
        # Unsupported hosts should not have to install tar or stage a download.
        for name, script in {
            "uname": 'case "$1" in -s) echo "$TEST_OS";; -m) echo "$TEST_ARCH";; *) exit 1;; esac',
            "curl": '> "$HOME/fetched"; exit 1',
        }.items():
            tool = tools / name
            tool.write_text("#!/bin/sh\n" + script + "\n")
            tool.chmod(0o755)
        hint = "cargo install --git https://github.com/strozynskiw/bonsai.git --locked bonsai"
        for system, arch, reason in [
            ("FreeBSD", "x86_64", "unsupported operating system"),
            ("Linux", "riscv64", "unsupported architecture"),
            ("MINGW32_NT-10.0-19045", "i686", "unsupported architecture"),
        ]:
            with self.subTest(system=system, arch=arch):
                env = dict(self.env, PATH=str(tools), TMPDIR=str(self.root), TEST_OS=system, TEST_ARCH=arch)
                result = subprocess.run(
                    ["/bin/sh", str(REPO / "install.sh")], env=env, capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 1)
                self.assertIn(reason, result.stderr)
                self.assertIn(hint, result.stderr)
                self.assertFalse((Path(env["HOME"]) / "fetched").exists())
                self.assertFalse(self.bin.exists())

    def test_windows_shells_ask_for_the_windows_build(self):
        # scripts/test_windows_install.py runs the installer on real Windows.
        tools = self.root / "tools"
        tools.mkdir()
        for name, script in {
            "uname": 'case "$1" in -s) echo "$TEST_OS";; -m) echo "$TEST_ARCH";; *) exit 1;; esac',
            "cygpath": 'echo "$2"',
            "curl": "exit 1",
        }.items():
            tool = tools / name
            tool.write_text("#!/bin/sh\n" + script + "\n")
            tool.chmod(0o755)
        for system, arch in [
            ("MINGW64_NT-10.0-22631", "x86_64"),
            ("MSYS_NT-10.0", "x86_64"),
            ("CYGWIN_NT-10.0", "x86_64"),
            ("UCRT64_NT-10.0-22631", "x86_64"),
            ("MINGW64_NT-10.0-26100-ARM64", "aarch64"),
        ]:
            with self.subTest(system=system, arch=arch):
                env = dict(self.env, PATH=f"{tools}:{os.defpath}", TEST_OS=system,
                           TEST_ARCH=arch, BONSAI_VERSION="v0.9.0")
                result = subprocess.run(
                    ["/bin/sh", str(REPO / "install.sh")], env=env, capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 1)
                self.assertIn("installing v0.9.0 (x86_64-pc-windows-msvc)", result.stderr)
                self.assertFalse(self.bin.exists())

    def test_cli_upgrade_never_installs_inside_an_existing_directory(self):
        # Exercise the actual final move with local, checksummed fixture bytes.
        tools = self.root / "tools"
        tools.mkdir()
        (tools / "curl").write_text("""#!/bin/sh
set -eu
while [ "$1" != -o ]; do url="$1"; shift; done
cp "$FIXTURE/${url##*/}" "$2"
""")
        (tools / "curl").chmod(0o755)
        archive = self.root / "cli.tar.gz"
        with tarfile.open(archive, "w:gz") as package:
            package.add(self.agent, arcname="bonsai")
        asset = {
            "archive": archive.name,
            "archive_sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "binary_sha256": hashlib.sha256(self.agent.read_bytes()).hexdigest(),
        }
        assets = [dict(asset, target=f"{arch}-{system}")
                  for arch in ("aarch64", "x86_64") for system in ("apple-darwin", "unknown-linux-gnu")]
        (self.root / "release-manifest.json").write_text(json.dumps({"assets": assets}, separators=(",", ":")))
        for kind in ("fresh", "upgrade", "directory", "link"):
            with self.subTest(kind=kind):
                folder = self.bin / kind
                folder.mkdir(parents=True)
                dest = folder / "bonsai"
                if kind == "upgrade":
                    dest.write_text("previous")
                if kind in ("directory", "link"):
                    if kind == "link":
                        target = self.root / "other"
                        target.mkdir()
                        dest.symlink_to(target, target_is_directory=True)
                    else:
                        dest.mkdir()
                    (dest / "bonsai").write_text("keep")
                env = dict(self.env, PATH=f"{tools}:{os.defpath}", FIXTURE=str(self.root),
                           BONSAI_INSTALL_DIR=str(folder), BONSAI_VERSION="v0.9.0",
                           BONSAI_NO_MODIFY_PATH="1", BONSAI_SKIP_SIGNATURE="1")
                result = subprocess.run(
                    ["/bin/sh", str(REPO / "install.sh")], env=env, capture_output=True, text=True,
                )
                if kind in ("fresh", "upgrade"):
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(dest.read_bytes(), self.agent.read_bytes())
                    self.assertTrue(os.access(dest, os.X_OK))
                else:
                    self.assertEqual((dest / "bonsai").read_text(), "keep")
                    self.assertEqual(dest.is_symlink(), kind == "link")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("is a directory", result.stderr)

    def test_cli_installer_skips_legacy_ui_tags_and_drafts(self):
        # Stop at the first manifest request, before any installation.
        tools = self.root / "tools"
        tools.mkdir()
        curl = tools / "curl"
        curl.write_text("""#!/bin/sh
case "$*" in
    *releases?per_page=*)
        while [ "$1" != -o ]; do shift; done
        printf '%s' '[{"tag_name":"ui-preview-1","draft":false},
                      {"tag_name":"v9.0.0","draft":true},
                      {"tag_name":"v1.2.3-rc.1","draft":false},
                      {"tag_name":"v1.2.2","draft":false}]' > "$2";;
    *) echo "$*" >&2; exit 1;;
esac
""")
        curl.chmod(0o755)
        self.env.pop("BONSAI_VERSION", None)
        self.env["PATH"] = str(tools) + os.pathsep + os.environ["PATH"]
        result = subprocess.run(
            ["sh", str(REPO / "install.sh")], env=self.env, capture_output=True, text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("/releases/download/v1.2.3-rc.1/release-manifest.json", result.stderr)

    def install(self, function, *sources):
        subprocess.run(
            ["bash", "-c", 'source "$1/scripts/desktop.sh"; shift; "$@"',
             "installer-test", str(REPO), function, *sources],
            env=self.env, check=True, capture_output=True, text=True,
        )

    def test_linux_upgrade_rejects_directory_destinations_before_replacing_either_file(self):
        for blocked in ("agent", "app"):
            for link in (False, True):
                with self.subTest(blocked=blocked, link=link):
                    prefix = self.root / f"{blocked}-{link}"
                    folder = prefix / "bin"
                    app = folder / "bonsai-desktop"
                    agent = prefix / "lib/bonsai-desktop/bonsai-agent"
                    folder.mkdir(parents=True)
                    agent.parent.mkdir(parents=True)
                    self.env["BONSAI_INSTALL_DIR"] = str(folder)
                    dest, other = (agent, app) if blocked == "agent" else (app, agent)
                    other.write_text("previous")
                    if link:
                        target = prefix / "elsewhere"
                        target.mkdir()
                        dest.symlink_to(target, target_is_directory=True)
                    else:
                        dest.mkdir()
                    (dest / blocked).write_text("keep")
                    with self.assertRaises(subprocess.CalledProcessError) as failed:
                        self.install("install_linux_app", self.image, self.agent)
                    self.assertIn("is a directory", failed.exception.stderr)
                    self.assertEqual(other.read_text(), "previous")
                    self.assertEqual((dest / blocked).read_text(), "keep")
                    self.assertEqual(dest.is_symlink(), link)
                    self.assertFalse(self.data.exists())

    def test_desktop_upgrade_preserves_the_public_cli(self):
        self.bin.mkdir()
        (self.bin / "bonsai").write_text("existing cli")
        self.install("install_linux_app", self.image, self.agent)
        self.agent.write_text("#!/bin/sh\necho updated\n")
        self.install("install_linux_app", self.image, self.agent)
        self.assertEqual(self.private.read_bytes(), self.agent.read_bytes())
        self.assertTrue(os.access(self.private, os.X_OK))
        self.assertEqual((self.bin / "bonsai").read_text(), "existing cli")

    def test_linux_install_registers_a_user_application(self):
        self.install("install_linux_app", self.image, self.agent)
        self.assertEqual((self.bin / "bonsai-desktop").read_bytes(), self.image.read_bytes())
        self.assertTrue(os.access(self.bin / "bonsai-desktop", os.X_OK))
        self.assertFalse((self.bin / "bonsai").exists())
        entry = self.data / "applications/dev.bonsai.desktop.desktop"
        self.assertTrue(entry.is_file())
        self.assertTrue((self.data / "icons/hicolor/128x128/apps/dev.bonsai.desktop.png").is_file())
        if shutil.which("desktop-file-validate"):
            subprocess.run(["desktop-file-validate", str(entry)], check=True)

    def test_relative_xdg_data_home_uses_the_standard_fallback(self):
        self.env["XDG_DATA_HOME"] = "relative-path"
        self.install("install_linux_app", self.image, self.agent)
        entry = Path(self.env["HOME"]) / ".local/share/applications/dev.bonsai.desktop.desktop"
        self.assertTrue(entry.is_file())

    def linux_ci(self, *, commit="a" * 40, missing_agent=False, missing_lib=False):
        tools = self.root / "tools"
        tools.mkdir()
        self.env.update(PATH=str(tools) + os.pathsep + self.env["PATH"],
                        COMMIT=commit, IMAGE=str(self.image), AGENT=str(self.agent),
                        SKIP_AGENT="yes" if missing_agent else "no")
        for name, script in {
            "uname": 'case "$1" in -s) echo Linux;; -m) echo x86_64;; esac',
            "ldd": "echo 'libwebkit2gtk-4.1.so => not found'" if missing_lib else "exit 0",
            "gh": """case "$1 $2" in
                "run list") echo 42;;
                "api "*) echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa;;
                "run download")
                    test "$3" = 42
                    while [ "$1" != --name ]; do shift; done
                    test "$2" = bonsai-desktop-x86_64-unknown-linux-gnu
                    while [ "$1" != --dir ]; do shift; done
                    echo "$COMMIT" > "$2/COMMIT"
                    touch "$2/app.deb";;
                *) exit 1;;
            esac""",
            "dpkg-deb": """test "$1" = -x && test -f "$2" || exit 1
                mkdir -p "$3/usr/bin" "$3/usr/lib/bonsai-desktop"
                cp "$IMAGE" "$3/usr/bin/bonsai-desktop"
                if [ "$SKIP_AGENT" = no ]; then
                    cp "$AGENT" "$3/usr/lib/bonsai-desktop/bonsai-agent"
                fi""",
        }.items():
            path = tools / name
            path.write_text("#!/bin/sh -e\n" + script + "\n")
            path.chmod(0o755)
        self.bin.mkdir()
        (self.bin / "bonsai").write_text("existing cli")
        (self.bin / "bonsai-desktop").write_text("existing desktop")
        self.private.parent.mkdir(parents=True)
        self.private.write_text("existing agent")
        return subprocess.run(
            ["bash", str(REPO / "scripts/desktop.sh"), "install", "--from-ci"],
            env=self.env, capture_output=True, text=True,
        )

    def test_failed_linux_install_cleans_up_only_its_staging_directories(self):
        self.bin.mkdir()
        mock = r"""
source "$1/scripts/desktop.sh"
PATH="$HOME/no-tools"
stage="$HOME/unrelated-stage"
helper="$HOME/unrelated-helper"
mkdir() { :; }
mktemp() {
  if [[ "$2" == "$INSTALL_DIR/"* ]]; then echo "$HOME/staging"; else echo "$HOME/helper"; fi
}
install() { return 37; }
rm() { echo "remove $2 $3"; }
install_linux_app "$2" "$3"
"""
        result = subprocess.run(
            ["/bin/bash", "-c", mock, "cleanup-test", str(REPO), self.image, self.agent],
            env=self.env, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 37, result.stderr)
        home = self.env["HOME"]
        self.assertEqual(result.stdout.strip(), f"remove {home}/staging {home}/helper")

    def test_failed_mac_ci_install_cleans_up_only_its_own_download(self):
        # No executable tools beyond this point. The fake image lacks the app.
        mock = r"""
source "$1/scripts/desktop.sh"
PATH="$HOME/no-tools"
work="$HOME/unrelated"
uname() { if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi; }
mktemp() { echo "$HOME/download"; }
gh() { if [[ $1 == api ]]; then printf '%040d\n' 0; fi; }
cat() { printf '%040d\n' 0; }
hdiutil() { if [[ $1 == attach ]]; then echo "attach $5"; else echo "detach $2"; fi; }
rm() { echo "remove $2"; }
install_from_ci 42
"""
        result = subprocess.run(
            ["/bin/bash", "-c", mock, "cleanup-test", str(REPO)],
            env=self.env, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("incomplete Bonsai app", result.stderr)
        download = Path(self.env["HOME"]) / "download"
        self.assertEqual(result.stdout.splitlines(), [
            f"attach {download}/mount", f"detach {download}/mount", f"remove {download}",
        ])

    def test_ci_installs_the_pair_privately(self):
        result = self.linux_ci()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((self.bin / "bonsai").read_text(), "existing cli")
        self.assertEqual(self.private.read_bytes(), self.agent.read_bytes())
        self.assertEqual((self.bin / "bonsai-desktop").read_bytes(), self.image.read_bytes())

    def assert_rejected_ci(self, message, **options):
        result = self.linux_ci(**options)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)
        self.assertEqual((self.bin / "bonsai").read_text(), "existing cli")
        self.assertEqual((self.bin / "bonsai-desktop").read_text(), "existing desktop")
        self.assertEqual(self.private.read_text(), "existing agent")

    def test_missing_agent_leaves_the_old_pair_alone(self):
        self.assert_rejected_ci("incomplete Bonsai app", missing_agent=True)

    def test_wrong_commit_leaves_the_old_pair_alone(self):
        self.assert_rejected_ci("commit does not match", commit="b" * 40)

    def test_missing_runtime_leaves_the_old_pair_alone(self):
        self.assert_rejected_ci("missing Linux runtime libraries", missing_lib=True)

    @unittest.skipUnless(sys.platform.startswith("linux") and shutil.which("gio"), "needs Linux GIO")
    def test_linux_launcher_preserves_quoted_paths_and_folder_arguments(self):
        self.bin = self.root / 'space $dollar `tick` "quote" \\slash %percent'
        self.env["BONSAI_INSTALL_DIR"] = str(self.bin)
        self.env["BONSAI_TEST_ARGS"] = str(self.root / "arguments")
        self.install("install_linux_app", self.image, self.agent)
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

    def test_only_a_busy_mac_disk_image_creation_retries_bundling(self):
        # Exercise the package path without a native toolchain, signing or mounts.
        desktop = self.root / "desktop"
        desktop.mkdir()
        (desktop / "Cargo.toml").write_text('version = "0.9.0"\n')
        (desktop / "tauri-cli.version").write_text("test\n")
        agent = self.root / "target/release/bonsai"
        agent.parent.mkdir(parents=True)
        shutil.copy(self.agent, agent)
        mock = r"""
source "$1/scripts/desktop.sh"
REPO="$2"
uname() { if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi; }
sleep() { :; }
codesign() { echo verify >> "$REPO/trace"; }
cargo() {
  case "$1 $2" in
    "build --release") return 0 ;;
    "tauri --version") echo "tauri-cli test" ;;
    "tauri build"|"tauri bundle")
      echo "tauri-$2" >> "$REPO/trace"
      if [[ $2 == build ]]; then echo "$FAILURE" >&2; return 7; fi
      if [[ $RETRY_STATUS != 0 ]]; then echo "$FAILURE" >&2; return "$RETRY_STATUS"; fi
      output=target/release/bundle
      mkdir -p "$output/macos/Bonsai.app/Contents/MacOS" "$output/dmg"
      cp "$REPO/target/release/bonsai" "$output/macos/Bonsai.app/Contents/MacOS/bonsai-agent"
      echo installer > "$output/dmg/Bonsai_0.9.0_aarch64.dmg" ;;
    *) return 99 ;;
  esac
}
build_desktop package
"""
        busy = ("Error failed to bundle project: error running bundle_dmg.sh: "
                "`failed to run /build/bundle_dmg.sh: hdiutil: create failed - Resource busy`")
        for failure, identity, retry_status, status, expected in [
            (busy, "", 0, 0, ["tauri-build", "tauri-bundle", "verify"]),
            (busy, "", 8, 8, ["tauri-build", "tauri-bundle"]),
            (busy, "Developer ID", 0, 7, ["tauri-build"]),
            (busy.replace("create", "attach"), "", 0, 7, ["tauri-build"]),
            (busy.replace("Resource busy", "Permission denied"), "", 0, 7, ["tauri-build"]),
            (busy + "\nsigning failed", "", 0, 7, ["tauri-build"]),
        ]:
            with self.subTest(failure=failure, identity=identity, status=status):
                (self.root / "trace").write_text("")
                env = {k: v for k, v in self.env.items() if not k.startswith(("APPLE_", "BONSAI_DESKTOP_"))}
                result = subprocess.run(
                    ["bash", "-c", mock, "package-test", str(REPO), str(self.root)],
                    env=dict(env, FAILURE=failure, APPLE_SIGNING_IDENTITY=identity, RETRY_STATUS=str(retry_status)),
                    capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual((self.root / "trace").read_text().splitlines(), expected)
                self.assertIn(failure, result.stderr)

    @unittest.skipUnless(sys.platform == "darwin", "needs macOS bundle tools")
    def test_mac_upgrade_stages_the_bundle_and_keeps_a_previous_copy(self):
        app = self.root / "source.app"
        binaries = app / "Contents/MacOS"
        binaries.mkdir(parents=True)
        shutil.copy(self.image, binaries / "bonsai-desktop")
        shutil.copy(self.agent, binaries / "bonsai-agent")
        # CI separately verifies the real signed bundle from the disk image.
        codesign = self.root / "codesign"
        codesign.write_text("#!/bin/sh\nexit 0\n")
        codesign.chmod(0o755)
        self.env["PATH"] = str(self.root) + os.pathsep + self.env["PATH"]
        (app / "build").write_text("first")
        self.install("install_mac_app", app)
        (app / "build").write_text("second")
        self.install("install_mac_app", app)
        destination = Path(self.env["BONSAI_APP_DIR"])
        self.assertEqual((destination / "Bonsai.app/build").read_text(), "second")
        self.assertEqual((destination / "Bonsai.previous.app/build").read_text(), "first")
        self.assertFalse(list(destination.glob(".bonsai-install.*")))

        # A failed verification of the staged copy must preserve both versions.
        codesign.write_text('#!/bin/sh\ncase "$4" in */.bonsai-install.*/*) exit 1;; esac\n')
        (app / "build").write_text("third")
        with self.assertRaises(subprocess.CalledProcessError) as failed:
            self.install("install_mac_app", app)
        self.assertIn("staged app failed verification", failed.exception.stderr)
        self.assertEqual((destination / "Bonsai.app/build").read_text(), "second")
        self.assertEqual((destination / "Bonsai.previous.app/build").read_text(), "first")
        self.assertFalse(list(destination.glob(".bonsai-install.*")))


if __name__ == "__main__":
    unittest.main()
