#!/usr/bin/env python3
"""Exercise the native WebKitGTK chat with a private X display and mock model."""

from contextlib import contextmanager, suppress
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def running(*args, **kwargs):
    with subprocess.Popen(args, start_new_session=True, **kwargs) as process:
        try:
            yield process
        finally:
            # Include the workspace server if a failed check leaves it behind.
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)


def wait_for(description, check):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.1)
    raise TimeoutError(f"Waiting for {description}")


def smoke():
    # Import only after starting the private accessibility bus.
    import pyatspi
    from gi.repository import GLib

    def xdo(*args):
        return subprocess.check_output(["xdotool", *args], text=True, timeout=5).strip()

    def root_property(name):
        return subprocess.check_output(["xprop", "-root", name], text=True).strip()

    def visible(label):
        def matches(node):
            # WebKit exposes paragraph contents through Text, not the name.
            return node.name == label or (
                node.getRole() == pyatspi.ROLE_PARAGRAPH
                and node.queryText().getText(0, -1) == label
            )

        def find():
            if app.poll() is not None:
                raise RuntimeError(f"Bonsai closed unexpectedly ({app.returncode})")
            context = GLib.MainContext.default()
            while context.pending():
                context.iteration(False)
            try:
                return pyatspi.findDescendant(desktop, matches)
            except GLib.Error:  # The initial loading window is replaced.
                return None

        return wait_for(label, find)

    home = Path.home()
    project = home / "Linux check"
    project.mkdir()
    url = home / "mock-url"
    mock = ROOT / ".agents/skills/verifier-web/mock_model.py"
    with running("openbox", "--sm-disable") as wm, running(sys.executable, mock, url):
        def ready():
            if wm.poll() is not None:
                raise RuntimeError(f"Openbox exited during startup ({wm.returncode})")
            return "window id #" in root_property("_NET_SUPPORTING_WM_CHECK")

        wait_for("window manager", ready)
        os.environ["OPENAI_COMPATIBLE_BASE_URL"] = wait_for(
            "mock model", lambda: url.exists() and url.read_text().strip())
        desktop = pyatspi.Registry.getDesktop(0)
        with running(sys.argv[1], project, cwd=project) as app:
            visible("Start your first agent")
            window = xdo("getactivewindow")

            def active():
                return root_property("_NET_ACTIVE_WINDOW").endswith(" " + hex(int(window)))

            xdo("windowminimize", window)
            wait_for("Bonsai to minimize", lambda: not active())
            xdo("key", "ctrl+alt+b")
            wait_for("Ctrl+Alt+B to restore Bonsai", active)
            xdo("key", "ctrl+k")
            visible("Search commands and sessions")
            xdo("type", "new agent")
            xdo("key", "Return")
            visible("What should the agent work on?")
            xdo("type", "hello desktop")
            xdo("key", "ctrl+Return")
            visible("Mock reply: hello desktop")
            server = subprocess.check_output(["pgrep", "-P", str(app.pid), "-x", "bonsai"])
            # The CLI can outlive its parent. Watch the original server through exit.
            fd = os.pidfd_open(int(server))
            try:
                xdo("key", "alt+F4")
                if app.wait(timeout=15) != 0:
                    raise RuntimeError(f"Bonsai exited with {app.returncode}")
                if not select.select([fd], [], [], 10)[0]:
                    raise RuntimeError("The workspace server survived closing the window")
            finally:
                os.close(fd)
            print("Linux desktop shortcuts, chat and exit passed")


def main():
    if len(sys.argv) != 3:
        sys.exit(f"Usage: {sys.argv[0]} <bonsai> <bonsai-desktop>")
    cli, app = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    with tempfile.TemporaryDirectory() as home:
        env = {
            "HOME": home, "XDG_RUNTIME_DIR": home, "PATH": os.environ["PATH"],
            "LANG": "C.UTF-8", "GDK_BACKEND": "x11", "LIBGL_ALWAYS_SOFTWARE": "1",
            "BONSAI_HOME": f"{home}/bonsai", "BONSAI_BIN": str(cli),
            "BONSAI_DOTENV": "0", "BONSAI_DISABLE_KEYRING": "1",
            "BONSAI_DISABLE_MODELS_FETCH": "1", "BONSAI_MEMORY_EMBEDDINGS": "off",
            "BONSAI_PROVIDER": "openai-compatible", "OPENAI_COMPATIBLE_MODEL": "mock-model",
            "OPENAI_COMPATIBLE_API_KEY": "synthetic-verifier-key",
        }
        # Keep Xvfb alive between the first xprop probe and Openbox connecting.
        subprocess.run([
            "xvfb-run", "-a", "-s", "-noreset -screen 0 1536x960x24", "dbus-run-session", "--",
            sys.executable, "-B", "-c", "from test_linux_desktop import smoke; smoke()", app,
        ], cwd=ROOT / "scripts", env=env, check=True, timeout=120)


if __name__ == "__main__":
    main()
