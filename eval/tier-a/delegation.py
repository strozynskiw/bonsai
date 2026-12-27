#!/usr/bin/env python3
"""Opt-in live Codex delegation pairs, using the original #144 workload."""

import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import tempfile
import time

BASELINE = Path(__file__).resolve().parents[1] / "evidence/parallel-delegation-deepseek-flash.json"
METHOD = json.loads(BASELINE.read_text())["method"]
LIMITS = METHOD["limits"]


def timing(intervals):
    """Return peak concurrent requests and union duration, in milliseconds."""
    active = peak = duration = previous = 0
    events = [(t, change) for a, b in intervals if b > a for t, change in [(a, 1), (b, -1)]]
    for t, change in sorted(events):  # End before start on adjacent intervals.
        if active:
            duration += t - previous
        active += change
        peak = max(peak, active)
        previous = t
    return peak, duration


def check_answers(messages, output):
    fixture = METHOD["fixture"]
    groups = [m["tool_calls"] for m in messages if m.get("tool_calls")]
    calls = [c for group in groups for c in group]
    replies = [m for m in messages if m["role"] == "tool"]
    by_id = {}
    for call, name in zip(calls, fixture):
        fn = call["function"]
        try:
            args = json.loads(fn["arguments"])
        except (ValueError, KeyError, TypeError):
            continue
        if (fn["name"] == "agent" and isinstance(args, dict) and args.get("agent") == "explore"
                and isinstance(args.get("prompt"), str) and name in args["prompt"]):
            by_id[call["id"]] = name
    order = [by_id.get(m.get("tool_call_id")) for m in replies]
    correct = (len(groups) == 1 and len(calls) == len(by_id) == 3 and order == list(fixture)
               and [str(m.get("content")).strip() for m in replies] == list(fixture.values())
               and [s.strip() for s in output.split(",")] == list(fixture.values()))
    return dict(correct=correct, result_order=order, by_id=by_id)


def evidence(db, result, width, wall_ms):
    session = (result.get("session_id"),)
    messages = [json.loads(row[0]) for row in db.execute(
        "SELECT raw_json FROM context_messages WHERE session_id=? ORDER BY seq", session)]
    answers = check_answers(messages, result.get("output") or "")
    by_id = answers.pop("by_id")
    requests, intervals, children, rereads = [], [], [], 0
    for row in db.execute("""
        SELECT lane_kind, parent_tool_call_id, provider_id, model, effective_reasoning, status,
               prompt_tokens, completion_tokens, cache_read_input_tokens, turn_cost_micros,
               delegated_parent_overlap, provider_attempts_json, created_at_ms
        FROM usage_turns WHERE session_id=? ORDER BY seq
    """, session):
        parent = row["lane_kind"] == "parent"
        if parent:
            rereads += row["delegated_parent_overlap"]
        lane = "parent" if parent else by_id.get(row["parent_tool_call_id"])
        attempts = json.loads(row["provider_attempts_json"])
        entry = {key: row[key] for key in ("provider_id", "model", "effective_reasoning", "status",
                                          "prompt_tokens", "completion_tokens", "cache_read_input_tokens",
                                          "turn_cost_micros")}
        entry.update(lane=lane, attempts_ms=[a["latency_ms"] for a in attempts])
        # Only a single attempt is anchored precisely at the turn's completion.
        if len(attempts) == 1:
            end = row["created_at_ms"]
            interval = (end - attempts[0]["latency_ms"], end)
            intervals.append(interval)
            if not parent:
                children.append(interval)
            entry["interval_ms"] = interval
        requests.append(entry)
    start = min((a for a, _ in intervals), default=0)
    for entry in requests:
        if "interval_ms" in entry:
            entry["interval_ms"] = [t - start for t in entry["interval_ms"]]
    peak, active = timing(children)
    outside = round(wall_ms - timing(intervals)[1], 3) if len(intervals) == len(requests) == 8 else None
    usage = result.get("usage") or {}
    lanes = [r["lane"] for r in requests]
    complete = (all(lanes.count(lane) == 2 for lane in ["parent", *METHOD["fixture"]])
                and all(r["status"] == "reported" and r["provider_id"] == "codex" for r in requests)
                and sum((r["prompt_tokens"] or 0) + (r["completion_tokens"] or 0)
                        for r in requests) == usage.get("total_tokens"))
    comparable = (result.get("status") == "completed" and answers["correct"] and complete
                  and rereads == 0 and outside is not None and peak == width)
    return dict(**answers, parent_rereads=rereads, requests=requests, peak_child_requests=peak,
                child_active_ms=active, outside_requests_ms=outside, comparable=comparable)


def summary(rows):
    pairs = [pair for pair in zip(rows[::2], rows[1::2]) if all(t["comparable"] for t in pair)]
    serial = [t["wall_ms"] for pair in pairs for t in pair if t["width"] == 1]
    parallel = [t["wall_ms"] for pair in pairs for t in pair if t["width"] == 3]
    return dict(comparable_pairs=len(pairs), best_serial_ms=min(serial, default=None),
                median_parallel_ms=statistics.median(parallel) if parallel else None)


def attempt(args, project, width):
    with tempfile.TemporaryDirectory(prefix="delegation-home-") as home:
        state = Path(home) / ".bonsai"
        env = dict(PATH=os.environ["PATH"], HOME=home, BONSAI_HOME=str(state),
                   BONSAI_DOTENV="0", BONSAI_PROVIDER="codex", BONSAI_DISABLE_KEYRING="1",
                   BONSAI_DISABLE_MODELS_FETCH="1", BONSAI_MEMORY_EMBEDDINGS="off")
        cmd = ["--model", args.model, "--effort", args.effort,
               "--isolation", "off", "--autonomy", "balanced"]
        # Initialize via the normal migrations and the supplied login launcher.
        subprocess.run([args.bonsai, "-p", "--prompt-budget", *cmd], cwd=project, env=env, timeout=60,
                       capture_output=True, check=True)
        path = state / "bonsai.db"
        if not path.resolve().is_relative_to(home) or not path.is_file() or path.stat().st_nlink != 1:
            raise SystemExit("Launcher must initialize a private trial database under BONSAI_HOME.")
        budget = dict(LIMITS, max_parallel_subagents=width)
        timeout = budget.pop("timeout_seconds")
        with closing(sqlite3.connect(path)) as db:
            db.row_factory = sqlite3.Row
            with db:
                db.execute("INSERT OR REPLACE INTO user_preferences(key,value) VALUES ('run_budget_json',?)",
                           (json.dumps(budget),))
            started = time.monotonic()
            try:
                proc = subprocess.run(
                    [args.bonsai, "-p", METHOD["prompt"], *cmd,
                     "--output-format", "json", "--timeout", str(timeout)],
                    cwd=project, env=env, capture_output=True, text=True, timeout=timeout + 10,
                )
            except subprocess.TimeoutExpired:
                return dict(width=width, status="timeout", comparable=False,
                            wall_ms=round((time.monotonic() - started) * 1000, 3))
            wall_ms = round((time.monotonic() - started) * 1000, 3)
            try:
                result = json.loads(proc.stdout)
            except ValueError:
                result = {}
            row = dict(width=width, wall_ms=wall_ms, exit_code=proc.returncode,
                       status=result.get("status", "no-result"), usage=result.get("usage"))
            row.update(evidence(db, result, width, wall_ms))
            saved = db.execute("SELECT value FROM user_preferences WHERE key='run_budget_json'").fetchone()
            actual = json.loads(saved[0]) if saved else {}
            if any(actual.get(key) != value for key, value in budget.items()):
                row.update(comparable=False, budget_mismatch=True)
            if proc.returncode:
                row["comparable"] = False
            return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bonsai", type=Path, required=True, help="isolated plan login launcher")
    parser.add_argument("--model", required=True)
    parser.add_argument("--effort", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.bonsai = args.bonsai.resolve()
    rows = []
    report = dict(provider="codex", model=args.model, effort=args.effort,
                  launcher_sha256=hashlib.sha256(args.bonsai.read_bytes()).hexdigest(),
                  fixture_source=BASELINE.name, limits=LIMITS, trials=rows)
    with tempfile.TemporaryDirectory(prefix="delegation-project-") as project, args.out.open("x") as out:
        for name, fact in METHOD["fixture"].items():
            (Path(project) / name).write_text(fact + "\n")
        for width in (1, 3, 3, 1, 1, 3):
            row = attempt(args, project, width)
            rows.append(row)
            report["summary"] = summary(rows)
            out.seek(0)
            out.write(json.dumps(report, indent=2) + "\n")
            out.truncate()
            out.flush()
            print(width, row["status"], row["wall_ms"], row["comparable"], flush=True)


if __name__ == "__main__":
    main()
