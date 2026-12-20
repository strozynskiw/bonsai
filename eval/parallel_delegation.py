#!/usr/bin/env python3
"""Compare serial and parallel Bonsai delegation with a local, scripted provider."""

import argparse
import hashlib
import json
import os
import re
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# Declaration order deliberately opposes the parallel completion order.
FACTS = {"routing": "route=/health", "cache": "ttl=120", "retry": "attempts=4"}
DELAYS_MS = {"routing": 800, "cache": 630, "retry": 460}
LIMITS = {"max_session_billed_tokens": 100_000, "max_tool_seconds": 10}
PROMPT = "Delegate one independent inspection per file and summarize the three settings."
PARENT = "parent"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def call(index, name, **args):
    return {
        "index": index,
        "id": f"call_{index}",
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }


def mock_tokens(value):
    """Charge for the actual wire payload, including tool definitions."""
    return (len(json.dumps(value, separators=(",", ":")).encode()) + 3) // 4


class Trial:
    def __init__(self, control=False):
        self.control = control
        self.intervals = {}
        self.charges = {lane: [] for lane in [PARENT, *FACTS]}
        self.errors = []
        self.start = time.monotonic()

    def respond(self, payload):
        messages = payload["messages"]
        user = " ".join(str(m["content"]) for m in messages if m["role"] == "user")
        replies = [m["content"] for m in messages if m["role"] == "tool"]
        scope = next((s for s in FACTS if f"scope={s}" in user), None)
        if scope:
            delta = self.child(scope, replies)
        elif PROMPT in user:
            delta = self.parent(replies)
        else:
            require("initialize fixture" in user, "unexpected model request")
            delta = {"content": "Ready."}

        prompt, completion = mock_tokens(payload), mock_tokens(delta)
        self.charges[scope or PARENT].append((prompt, completion))
        finish = "tool_calls" if "tool_calls" in delta else "stop"
        return {
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            "usage": {
                "prompt_tokens": prompt,
                "completion_tokens": completion,
                "total_tokens": prompt + completion,
            },
        }

    def child(self, scope, replies):
        if not replies:
            return {"tool_calls": [call(0, "read", path=f"{scope}.txt")]}
        require(len(replies) == 1 and FACTS[scope] in replies[0], f"missing read for {scope}")
        # Time the second request only, after the child has supplied real file bytes.
        start = time.monotonic()
        if not self.control:
            time.sleep(DELAYS_MS[scope] / 1000)
        end = time.monotonic()
        self.intervals[scope] = [round((t - self.start) * 1000, 3) for t in (start, end)]
        return {"content": FACTS[scope]}

    def parent(self, replies):
        if not replies:
            return {
                "tool_calls": [
                    call(i, "agent", agent="explore", prompt=f"scope={s} Read {s}.txt and report its setting.")
                    for i, s in enumerate(FACTS)
                ]
            }
        require(replies[:3] == list(FACTS.values()), "parent received incorrect or reordered results")
        if self.control and len(replies) == 3:
            return {"tool_calls": [call(0, "read", path="routing.txt")]}
        return {"content": ", ".join(replies[:3])}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b'{"data":[{"id":"fixture"}]}')

    def do_POST(self):
        trial = self.server.trial
        try:
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            chunk = trial.respond(payload)
        except (ValueError, KeyError, TypeError) as error:
            trial.errors.append(str(error))
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())


def peak_overlap(intervals):
    """Half-open intervals exclude adjacent requests from the overlap count."""
    return max(sum(a <= t < b for a, b in intervals) for t, _ in intervals)


def plan_widths(stderr):
    # The agent logs the conflict plan before applying the concurrency cap.
    plain = re.sub(r"\x1b\[[0-9;]*m", "", stderr)
    plans = re.findall(r"planned tool-call batches tool_calls=3 .*?widths=(\[[\d, ]+\])", plain)
    require(len(plans) == 1, "expected one three-call plan in bonsai::batching")
    return json.loads(plans[0])


def evidence(db, result, trial):
    session = (result["session_id"],)
    messages = [json.loads(row[0]) for row in db.execute(
        "SELECT raw_json FROM context_messages WHERE session_id=? ORDER BY seq", session
    )]
    calls = [c for m in messages for c in m.get("tool_calls") or []]
    names = [c["function"]["name"] for c in calls]
    require(names == ["agent"] * 3 + ["read"] * int(trial.control), f"unexpected parent calls {names}")
    by_id = {c["id"]: s for c, s in zip(calls, FACTS)}
    require(len(by_id) == 3, "missing or duplicate delegation IDs")
    replies = [m for m in messages if m["role"] == "tool"]
    require([m["tool_call_id"] for m in replies] == [c["id"] for c in calls], "result ID mismatch")
    require([m["content"] for m in replies[:3]] == list(FACTS.values()), "incorrect persisted results")

    rows = db.execute("""
        SELECT lane_kind, lane_id, parent_tool_call_id, status, finish_reason,
               prompt_tokens, completion_tokens, delegated_parent_overlap
        FROM usage_turns WHERE session_id=? ORDER BY seq
    """, session)
    charges = {lane: [] for lane in trial.charges}
    lanes, finished, rereads = {}, [], 0
    for kind, lane_id, parent_id, status, finish, prompt, completion, overlap in rows:
        require(status == "reported", "incomplete usage")
        if kind == "parent":
            lane = PARENT
            rereads += overlap
        else:
            require(kind == "subagent" and parent_id in by_id, "unattributed child")
            lane = by_id[parent_id]
            require(lanes.setdefault(lane, lane_id) == lane_id, "child changed lanes")
            if finish == "stop":
                finished.append(lane)
        charges[lane].append((prompt, completion))

    require(len(set(lanes.values())) == 3, "expected three distinct child lanes")
    require(sorted(finished) == sorted(FACTS), "missing or duplicate terminal child result")
    require(charges == trial.charges, "stored usage differs from provider usage")
    for lane, turns in charges.items():
        expected = 3 if trial.control and lane == PARENT else 2
        require(len(turns) == expected, f"unexpected provider turn count for {lane}")
    tokens = {lane: sum(p + c for p, c in turns) for lane, turns in charges.items()}
    total = sum(tokens.values())
    require(total == result["usage"]["total_tokens"], "headless and ledger totals disagree")
    require(0 < total <= LIMITS["max_session_billed_tokens"], "outside token budget")
    return {
        "completion_order": finished,
        "result_order": [by_id[m["tool_call_id"]] for m in replies[:3]],
        "parent_rereads": rereads,
        "tokens_by_lane": tokens,
        "total_tokens": total,
    }


def execute(binary, root, server, prompt, trial):
    server.trial = trial
    env = {
        "HOME": str(root), "PATH": os.environ["PATH"], "BONSAI_HOME": str(root / "state"),
        "BONSAI_DISABLE_KEYRING": "1", "BONSAI_DOTENV": "0", "BONSAI_DISABLE_MODELS_FETCH": "1",
        "BONSAI_MEMORY_EMBEDDINGS": "off", "BONSAI_PROVIDER": "openai-compatible",
        "OPENAI_COMPATIBLE_MODEL": "fixture", "OPENAI_COMPATIBLE_API_KEY": "fixture",
        "OPENAI_COMPATIBLE_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
        "RUST_LOG": "off,bonsai::batching=debug",
    }
    trial.start = time.monotonic()
    proc = subprocess.run(
        [binary, "-p", prompt, "--output-format", "json", "--isolation", "off"],
        cwd=root / "project", env=env, capture_output=True, text=True, timeout=30,
    )
    wall_ms = round((time.monotonic() - trial.start) * 1000, 3)
    require(not trial.errors, ", ".join(trial.errors))
    return proc, wall_ms


def configure(db, width, **overrides):
    settings = dict(LIMITS, max_parallel_subagents=width, **overrides)
    with db:
        db.execute(
            "INSERT OR REPLACE INTO user_preferences(key,value) VALUES ('run_budget_json',?)",
            (json.dumps(settings),),
        )


def check_budget(binary, root, server, db):
    # A run below the generous cap cannot, by itself, prove the cap was loaded.
    configure(db, 3, max_session_billed_tokens=1)
    trial = Trial()
    proc, _ = execute(binary, root, server, PROMPT, trial)
    require(
        proc.returncode != 0 and "billed-token budget" in proc.stderr,
        "one-token control did not exhaust the billed-token budget",
    )
    require(
        len(trial.charges[PARENT]) == 1 and not any(trial.charges[s] for s in FACTS),
        "one-token control launched additional requests",
    )


def run_trial(binary, root, server, db, width, control=False):
    configure(db, width)
    trial = Trial(control)
    proc, wall_ms = execute(binary, root, server, PROMPT, trial)
    require(proc.returncode == 0, f"bonsai exited {proc.returncode}: {proc.stderr[-400:]}")
    report = evidence(db, json.loads(proc.stdout), trial)
    require(trial.intervals.keys() == FACTS.keys(), "missing child request timing")
    return {
        "width": width, "planned_widths": plan_widths(proc.stderr), "wall_ms": wall_ms,
        "child_request_intervals_ms": trial.intervals,
        "peak_overlap": peak_overlap(trial.intervals.values()),
        **report,
    }


def grade(trials):
    serial = [t for t in trials if t["width"] == 1]
    parallel = [t for t in trials if t["width"] == 3]
    require(serial and len(serial) == len(parallel), "expected paired serial and parallel trials")
    fastest = min(t["wall_ms"] for t in serial)
    cheapest = min(t["total_tokens"] for t in serial)
    median_ms = statistics.median(t["wall_ms"] for t in parallel)
    most_tokens = max(t["total_tokens"] for t in parallel)
    checks = {
        "planned_together": all(t["planned_widths"] == [3] for t in trials),
        "serial_baseline": all(
            t["peak_overlap"] == 1 and t["completion_order"] == list(FACTS) for t in serial
        ),
        "actual_overlap": all(t["peak_overlap"] >= 2 for t in parallel),
        "reverse_completion": all(t["completion_order"] == list(reversed(FACTS)) for t in parallel),
        "declared_result_order": all(t["result_order"] == list(FACTS) for t in trials),
        "no_parent_rereads": all(t["parent_rereads"] == 0 for t in trials),
        "wall_time": median_ms * 10 <= fastest * 7,
        "token_cost": most_tokens * 4 <= cheapest * 5,
    }
    return {
        "best_serial_ms": fastest, "median_parallel_ms": median_ms,
        "speedup_percent": round(100 * (1 - median_ms / fastest), 2),
        "best_serial_tokens": cheapest, "max_parallel_tokens": most_tokens,
        "token_ratio": round(most_tokens / cheapest, 4),
        "checks": checks, "passed": all(checks.values()),
    }


def evaluate(binary, pairs):
    digest = hashlib.sha256()
    with binary.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            digest.update(chunk)
    with tempfile.TemporaryDirectory() as temp, ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        root = Path(temp)
        project = root / "project"
        project.mkdir()
        for scope, fact in FACTS.items():
            (project / f"{scope}.txt").write_text(fact + "\n", encoding="utf-8")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            # Bootstrap the isolated database through the CLI's own migrations.
            proc, _ = execute(binary, root, server, "initialize fixture", Trial())
            require(proc.returncode == 0, "could not initialize fixture database")
            with closing(sqlite3.connect(root / "state" / "bonsai.db")) as db:
                check_budget(binary, root, server, db)
                control = run_trial(binary, root, server, db, 3, control=True)
                require(control["parent_rereads"] == 1, "reread control did not register exactly once")
                trials = []
                for i in range(pairs):
                    for width in ((1, 3) if i % 2 == 0 else (3, 1)):
                        trials.append(run_trial(binary, root, server, db, width))
        finally:
            server.shutdown()
    return {
        "evaluation": "parallel-delegation-v1", "provider": "loopback-mock",
        "binary_sha256": digest.hexdigest(), "one_token_control": "exhausted_before_children",
        "token_source": "synthetic, one token per four serialized bytes rounded up",
        "limits": LIMITS, "delays_ms": DELAYS_MS, "control_rereads": control["parent_rereads"],
        "trials": trials, **grade(trials),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/bonsai"))
    parser.add_argument("--pairs", type=int, default=3)
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be positive")
    try:
        report = evaluate(args.binary.resolve(), args.pairs)
    except (ValueError, KeyError, TypeError, OSError, sqlite3.Error, subprocess.TimeoutExpired) as error:
        report = {"passed": False, "error": str(error)}
    print(json.dumps(report, indent=2))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
