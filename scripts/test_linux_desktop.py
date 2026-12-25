#!/usr/bin/env python3
"""Exercise the native WebKitGTK chat on private X11 and Wayland displays."""

import argparse
from contextlib import contextmanager, suppress
import os
from pathlib import Path
import re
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


@contextmanager
def wayland_display(home):
    import dbus

    # Xvfb provides Sway with a virtual screen, keyboard and pointer.
    # Bonsai gets only the Wayland socket, with XWayland disabled.
    config = home / "sway.conf"
    config.write_text("xwayland disable\noutput * mode 1536x960\nbindsym Alt+F4 kill\n")
    with running("sway", "-c", config) as compositor:
        def display():
            if compositor.poll() is not None:
                raise RuntimeError(f"Sway exited during startup ({compositor.returncode})")
            return next((p.name for p in home.glob("wayland-*") if p.is_socket()), None)

        os.environ["WAYLAND_DISPLAY"] = wait_for("Wayland display", display)
        bus = dbus.SessionBus()
        service = "org.freedesktop.Notifications"
        with running("mako", "--default-timeout=0", "--anchor=top-right") as daemon:
            def ready():
                if daemon.poll() is not None:
                    raise RuntimeError(f"Mako exited during startup ({daemon.returncode})")
                # Calling makoctl too early can launch a second daemon via D-Bus.
                return bus.name_has_owner(service)

            wait_for("desktop notification service", ready)
            yield dbus.Interface(bus.get_object(service, "/fr/emersion/Mako"), "fr.emersion.Mako")


def xdo(*args):
    return subprocess.check_output(["xdotool", *args], text=True, timeout=5).strip()


def check_window_bounds(info, extents, display):
    """Check the Openbox frame, including its decorations, in root pixels."""
    def field(name):
        match = re.search(rf"^\s*{name}:\s*(-?\d+)\s*$", info, re.MULTILINE)
        if not match:
            raise RuntimeError(f"Missing xwininfo field {name}")
        return int(match[1])

    edges = re.fullmatch(r"_NET_FRAME_EXTENTS\(CARDINAL\) = (\d+), (\d+), (\d+), (\d+)", extents.strip())
    if not edges:
        raise RuntimeError(f"Missing Openbox frame extents: {extents.strip()}")
    left, right, top, bottom = map(int, edges.groups())
    x = field("Absolute upper-left X") - left
    y = field("Absolute upper-left Y") - top
    width = field("Width") + left + right
    height = field("Height") + top + bottom
    display_width, display_height = map(int, display.split())
    if x < 0 or y < 0 or x + width > display_width or y + height > display_height:
        raise RuntimeError(
            f"Bonsai frame {width}x{height}{x:+d}{y:+d} does not fit "
            f"{display_width}x{display_height}")


def command(visible, name):
    xdo("key", "ctrl+k")
    # WebKitGTK exposes focus on the active result inside the dialog.
    visible("Command palette")
    xdo("type", name)
    xdo("key", "Return")


def wait_for_file_approval(visible, *, focused=False):
    visible("Allow these file changes?", focused=focused)
    # ApprovalDeck ignores clicks for 400 ms after a card appears, even
    # when AT-SPI already reports the buttons as enabled. Answer only once.
    time.sleep(0.5)


def review_chat(visible, click, project):
    import pyatspi

    source = project / "calc.py"
    original = "def add(a, b):\n    return a + b\n\ndef sub(a, b):\n    return a - b\n"
    source.write_text(original)
    command(visible, "new agent")
    visible("What should the agent work on?", focused=True)
    xdo("type", "split showcase")
    xdo("key", "ctrl+Return")
    wait_for_file_approval(visible)
    click("Allow once", enabled=True)
    visible("Open the calc.py diff to compare the changes.")
    edited = source.read_text()
    if "return result" not in edited:
        raise RuntimeError("The mock edit did not reach calc.py")

    # Keep an unsent chat message through both trips to Review.
    command(visible, "write a message")
    visible("Message", focused=True)
    xdo("type", "hello desktop")
    # Completed tool calls collapse into a summary with a variable duration.
    visible("Review changes")
    click(re.compile(r"(?:›\s*)?Read 1 file · Edited calc\.py.*"))
    click(re.compile(r"(?:›\s*)?calc\.py Modified .*"))
    click("Comment on calc.py, line 2")
    visible("Comment", focused=True)
    xdo("type", "why does this work?")
    # The autonomy menu also has an Ask option.
    click("Ask", pyatspi.ROLE_RADIO_BUTTON)
    # Both send actions stay disabled until the previous run finishes, which
    # can be after its last reply renders.
    click("Ask read-only", enabled=True)
    visible("Read-only review complete. The addition returns the sum of both inputs.")
    if source.read_text() != edited:
        raise RuntimeError("The read-only question changed calc.py")
    click("Review Ask on calc.py:2 — why does this work?")
    click("View in chat")

    click("Comment on calc.py, line 3")
    visible("Comment", focused=True)
    xdo("type", "simplify return")
    click("Send now", enabled=True)
    wait_for_file_approval(visible)
    click("Allow once", enabled=True)
    visible("Updated calc.py to return the sum directly. Please review the second edit.")
    if source.read_text() != original:
        raise RuntimeError("The approved fix did not restore the direct return")
    click("Review Fix on calc.py:3 — simplify return")
    click("View in chat")
    # The last reply can render before the run finishes. The composer accepts
    # drafts then, but ignores Ctrl+Enter until Send becomes available.
    visible(re.compile(r"↑?\s*Send"), enabled=True, role=pyatspi.ROLE_PUSH_BUTTON)
    command(visible, "write a message")
    message = visible("Message", focused=True)
    if message.queryText().getText(0, -1) != "hello desktop":
        raise RuntimeError("The chat draft changed while reviewing calc.py")
    xdo("key", "ctrl+Return")
    visible("Mock reply: hello desktop")


def wayland_alert(visible, mock, project, mako):
    def open_request():
        visible("Allow once")
        visible("Deny")
        wait_for_file_approval(visible, focused=True)
        if (project / "notes.txt").exists():
            raise RuntimeError("Opening the request approved the write")

    import pyatspi

    command(visible, "settings notifications")
    # The checkbox label also includes its help text in WebKitGTK.
    alerts = visible(re.compile(r"Desktop alerts.*", re.S),
                     role=pyatspi.ROLE_CHECK_BOX, enabled=True)
    if alerts.getState().contains(pyatspi.STATE_CHECKED):
        raise RuntimeError("Desktop alerts unexpectedly enabled in a fresh profile")
    if not alerts.queryAction().doAction(0):
        raise RuntimeError("Could not enable native notifications")
    visible("Send test alert", enabled=True)
    command(visible, "new agent")
    visible("What should the agent work on?", focused=True)
    # Hold the reply until Settings is in front. A foreground approval
    # intentionally generates no banner, even if a later poll sees it.
    mock.send_signal(signal.SIGSTOP)
    try:
        xdo("type", "write notes.txt")
        xdo("key", "ctrl+Return")
        visible("Stop")
        command(visible, "settings notifications")
        visible("Send test alert")
    finally:
        mock.send_signal(signal.SIGCONT)

    message, = wait_for("Bonsai approval notification", mako.ListNotifications)
    if (message["summary"] != "Bonsai" or message["body"] != "Session 1 needs your approval"
            or message["actions"].get("default") != "Open"):
        raise RuntimeError("Expected a private approval notification for session 1")
    # Mako lists notifications before the compositor paints the banner.
    # Move over the top-right banner and give it time to map before clicking.
    xdo("mousemove", "1460", "34", "sleep", "0.5", "click", "1")
    open_request()
    command(visible, "settings notifications")
    if not visible("Send test alert", enabled=True).queryAction().doAction(0):
        raise RuntimeError("Could not request a test alert")
    test = wait_for("test alert", lambda: next(
        (n for n in mako.ListNotifications() if n["body"] == "This is a test alert from Bonsai."), None))
    if test["summary"] != "Bonsai" or test.get("actions"):
        raise RuntimeError("The test alert must not open a session")
    xdo("key", "ctrl+shift+j")
    open_request()
    # Finish the mock turn before measuring the idle server's shutdown.
    if not visible("Deny").queryAction().doAction(0):
        raise RuntimeError("Could not decline the test write")
    visible("Done.")
    print("Wayland notification action and Ctrl+Shift+J focused the unanswered approval")


def smoke():
    # Import only after starting the private accessibility bus.
    import pyatspi
    from gi.repository import GLib

    def root_property(name):
        return subprocess.check_output(["xprop", "-root", name], text=True).strip()

    def visible(label, focused=False, role=None, enabled=False):
        def matches(node):
            if role is not None and node.getRole() != role:
                return False
            if focused and not node.getState().contains(pyatspi.STATE_FOCUSED):
                return False
            if enabled and not node.getState().contains(pyatspi.STATE_ENABLED):
                return False
            if isinstance(label, re.Pattern):
                return label.fullmatch(node.name or "")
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

    def click(label, role=None, enabled=False):
        # A re-render can replace the node between lookup and activation, so
        # look it up again until one activation succeeds.
        def activate():
            node = visible(label, role=role, enabled=enabled)
            try:
                return node.queryAction().doAction(0)
            except GLib.Error:
                return False

        try:
            wait_for(f"{label} to activate", activate)
        except TimeoutError:
            raise RuntimeError(f"Could not activate {label}") from None

    def connect_provider(endpoint):
        visible("Search providers", focused=True)
        xdo("type", "openai-compatible")
        xdo("key", "Return")
        visible("Endpoint URL", focused=True)
        xdo("key", "ctrl+a")
        xdo("type", endpoint)
        xdo("key", "Tab", "Tab")
        visible("Model ID (optional)", focused=True)
        xdo("key", "ctrl+a")
        xdo("type", "mock-model")
        click("Connect and open", enabled=True)

    def review_trust(current, choice):
        xdo("key", "ctrl+comma")
        click("Project", enabled=True)
        click("Manage workspace trust…", enabled=True)
        visible(f"This folder is {current}")
        click(choice, enabled=True)
        visible("What should the agent work on?", enabled=True)

    home = Path.home()
    project = home / "Linux check"
    project.mkdir()
    url = home / "mock-url"
    mock = ROOT / ".agents/skills/verifier-web/mock_model.py"
    wayland = os.environ["GDK_BACKEND"] == "wayland"
    display = wayland_display(home) if wayland else running("openbox", "--sm-disable")
    with display as wm, running(sys.executable, mock, url) as model:
        if not wayland:
            def ready():
                if wm.poll() is not None:
                    raise RuntimeError(f"Openbox exited during startup ({wm.returncode})")
                return "window id #" in root_property("_NET_SUPPORTING_WM_CHECK")

            wait_for("window manager", ready)
        endpoint = wait_for(
            "mock model", lambda: url.exists() and url.read_text().strip())
        desktop = pyatspi.Registry.getDesktop(0)
        env = os.environ.copy()
        if wayland:
            env.pop("DISPLAY")
            env.update(BONSAI_PROVIDER="openai-compatible", OPENAI_COMPATIBLE_MODEL="mock-model",
                       OPENAI_COMPATIBLE_API_KEY="synthetic-verifier-key", OPENAI_COMPATIBLE_BASE_URL=endpoint)
        # Keep the local server's authentication details out of CI logs.
        if not wayland:
            with (home / "cancel.log").open("w") as log, running(sys.argv[1], project, cwd=project, env=env, stderr=log) as app:
                visible("Do you trust this folder?")
                click("Cancel", enabled=True)
                if app.wait(timeout=15) != 0:
                    raise RuntimeError("Cancelling first-run trust did not close the app cleanly")
        # A cancelled first open must leave the decision unset.
        with (home / "app.log").open("w") as log, running(sys.argv[1], project, cwd=project, env=env, stderr=log) as app:
            visible("Do you trust this folder?")
            click("Keep restricted", enabled=True)
            if not wayland:
                connect_provider(endpoint)
            visible("What should the agent work on?", enabled=True)
            if wayland:
                wayland_alert(visible, model, project, wm)
            else:
                review_trust("restricted", "Trust and reopen")
                review_trust("trusted", "Restrict and reopen")
                print("Verified cancellation, restricted startup, provider setup, trust and revocation")
                window = xdo("getactivewindow")
                # Ubuntu 24.04's xdotool 3.20160805 translates the client
                # offset twice for reparented windows. Read root coordinates
                # directly, then count the Openbox decorations exactly once.
                info = subprocess.check_output(["xwininfo", "-id", window], text=True, timeout=5)
                extents = subprocess.check_output(
                    ["xprop", "-id", window, "_NET_FRAME_EXTENTS"], text=True, timeout=5)
                check_window_bounds(info, extents, xdo("getdisplaygeometry"))

                def active():
                    return root_property("_NET_ACTIVE_WINDOW").endswith(" " + hex(int(window)))

                xdo("windowminimize", window)
                wait_for("Bonsai to minimize", lambda: not active())
                xdo("key", "ctrl+alt+b")
                wait_for("Ctrl+Alt+B to restore Bonsai", active)
                review_chat(visible, click, project)
            server = subprocess.check_output(["pgrep", "-P", str(app.pid), "-x", "bonsai-agent"])
            # The app must reap this exact server before exiting.
            fd = os.pidfd_open(int(server))
            try:
                xdo("key", "alt+F4")
                if app.wait(timeout=15) != 0:
                    raise RuntimeError(f"Bonsai exited with {app.returncode}")
                if not select.select([fd], [], [], 0)[0]:
                    raise RuntimeError("The workspace server survived closing the window")
            finally:
                os.close(fd)
            print(f"Linux {os.environ['GDK_BACKEND']} desktop smoke test passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wayland", action="store_true", help="Run the native Wayland alert check")
    parser.add_argument("app", type=Path)
    args = parser.parse_args()
    app = args.app.resolve(strict=True)
    with tempfile.TemporaryDirectory() as home:
        env = {
            "HOME": home, "XDG_RUNTIME_DIR": home, "PATH": os.environ["PATH"],
            "LANG": "C.UTF-8", "GDK_BACKEND": "x11", "LIBGL_ALWAYS_SOFTWARE": "1",
            "BONSAI_HOME": f"{home}/bonsai", "BONSAI_BIN": f"{home}/missing-cli",
            "BONSAI_DOTENV": "0", "BONSAI_DISABLE_KEYRING": "1",
            "BONSAI_DISABLE_MODELS_FETCH": "1", "BONSAI_MEMORY_EMBEDDINGS": "off",
        }
        if args.wayland:
            env.update(GDK_BACKEND="wayland", XDG_SESSION_TYPE="wayland", WLR_BACKENDS="x11",
                       WLR_RENDERER="pixman")
        # Keep Xvfb alive between the first xprop probe and Openbox connecting.
        # Match the Sway output on Wayland; X11 uses a smaller screen that the
        # default window would overflow without the work-area clamp.
        screen = "1536x960" if args.wayland else "1366x768"
        subprocess.run([
            "xvfb-run", "-a", "-s", f"-noreset -screen 0 {screen}x24", "dbus-run-session", "--",
            sys.executable, "-B", "-c", "from test_linux_desktop import smoke; smoke()", app,
        ], cwd=ROOT / "scripts", env=env, check=True, timeout=120)


if __name__ == "__main__":
    main()
