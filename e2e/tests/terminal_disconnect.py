"""Close a real PTY during startup and after input via /dev/tty."""

import argparse
import fcntl
import os
from pathlib import Path
import re
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time


ROOT = Path(__file__).resolve().parents[2]


def controlling_terminal():
    os.setsid()
    fcntl.ioctl(1, termios.TIOCSCTTY, 0)
    # Exercise EOF detection even when no shell forwards a hangup signal.
    signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGHUP})


def wait_for(master, *markers):
    deadline = time.monotonic() + 20
    data = bytearray()
    while not all(marker in data for marker in markers):
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
            raise TimeoutError(f"terminal did not render {markers!r}")
        chunk = os.read(master, 65536)
        if not chunk:
            raise EOFError(f"terminal closed before {markers!r}")
        data.extend(chunk)


def check(binary, cwd, redirected):
    master, slave = os.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 65, 220, 0, 0))
        verifier = subprocess.Popen(
            [ROOT / "e2e/verifier.sh", "--binary", binary],
            cwd=cwd,
            stdin=subprocess.DEVNULL if redirected else slave,
            stdout=slave,
            stderr=slave,
            env={**os.environ, "TERM": "xterm-256color"},
            start_new_session=not redirected,
            preexec_fn=controlling_terminal if redirected else None,
        )
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)

    try:
        if redirected:
            wait_for(master, b"Welcome to Bonsai")
            os.write(master, b"\x1b")
            wait_for(master, b"Coding", b"Input")
        else:
            # Do not reply to the keyboard capability query. Disconnect
            # while crossterm is still inside the synchronous startup probe.
            wait_for(master, b"\x1b[?u")
    finally:
        os.close(master)
        try:
            code = verifier.wait(timeout=8)
        except subprocess.TimeoutExpired:
            # Only this test's private session. Let the verifier finalize
            # its manifest and release its locks after reaping Bonsai.
            stopped = subprocess.run(
                ["pkill", "-KILL", "-P", str(verifier.pid), "-x", re.escape(binary.name)]
            )
            code = verifier.wait(timeout=45)
            # A different verifier can hold the evidence retention lock for
            # up to 30 seconds after Bonsai itself has already exited.
            if stopped.returncode != 1:
                raise
    if code not in (0, 1, 129):
        raise RuntimeError(f"unexpected verifier exit code {code}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/bonsai")
    args = parser.parse_args()
    for redirected in (False, True):
        with tempfile.TemporaryDirectory() as cwd:
            check(args.binary.resolve(), cwd, redirected)
        print("PASS redirected stdin" if redirected else "PASS startup disconnect")
