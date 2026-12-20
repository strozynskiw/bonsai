"""Measure tmux send-keys to matching terminal output on a private verifier pane."""
import csv
import os
import re
import select
import shlex
import statistics
import string
import subprocess
import sys
import time
from pathlib import Path

tmux, socket, session, home, evidence, phase = sys.argv[1:]
fifo = Path(home) / f"frames-{phase}"
os.mkfifo(fifo)
fd = os.open(fifo, os.O_RDWR | os.O_NONBLOCK)


def tm(command, *args):
    return subprocess.check_output([tmux, "-L", socket, command, "-t", session, *args])


def read(timeout):
    if select.select([fd], [], [], timeout)[0]:
        return os.read(fd, 65536)
    return b""


def drain():
    limit = time.monotonic() + 2
    while read(0.06) and time.monotonic() < limit:
        pass


def sample(key):
    start = time.perf_counter_ns()
    tm("send-keys", "-l", key)
    data = b""
    while key.encode() not in re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", data):
        data += read(0.25)
        if time.perf_counter_ns() - start > 3e9:
            raise TimeoutError(f"no echo for {key}")
    elapsed = (time.perf_counter_ns() - start) / 1e6
    drain()
    return elapsed


try:
    tm("pipe-pane", "-O", "cat > " + shlex.quote(str(fifo)))
    for width, height in [(140, 40), (180, 55), (220, 65)]:
        tm("resize-window", "-x", str(width), "-y", str(height))
        time.sleep(0.3)
        drain()
        # Two warmups, then report nearest-rank p95 for the 26 timed keys.
        timings = [sample(k) for k in "XZ" + string.ascii_uppercase][2:]
        if string.ascii_uppercase.encode() not in tm("capture-pane", "-p"):
            raise AssertionError("typed text missing from composer")
        tm("send-keys", "Escape")
        with (Path(evidence) / "latency.csv").open("a", encoding="utf-8") as out:
            csv.writer(out).writerow([phase, width, height, *timings])
        print(f"{phase} {width}x{height}: median {statistics.median(timings):.2f} ms, "
              f"p95 {sorted(timings)[-2]:.2f} ms", flush=True)
finally:
    tm("pipe-pane")
    os.close(fd)
