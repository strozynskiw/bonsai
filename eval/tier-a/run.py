#!/usr/bin/env python3
"""Tier A harness-quality suite runner (stdlib only). See README.md."""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
import math
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import tomllib
from collections import Counter
from contextlib import closing
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
TASKS = HERE / "tasks"
LANGUAGES = {"rust", "python", "typescript", "go", "shell"}
CATEGORIES = {"bugfix", "feature", "refactor", "debug", "behavior"}
# Build/tool output that never counts as an agent change.
IGNORED_PARTS = {".git", "target", "__pycache__", "node_modules", ".bonsai", ".pytest_cache"}
GRADE_TIMEOUT = 120


# ---------------------------------------------------------------- tasks


class TaskError(Exception):
    pass


def load_task(path: Path) -> dict:
    meta = tomllib.loads((path / "task.toml").read_text())
    required = {"id", "language", "category", "prompt", "allowed"}
    missing = required - meta.keys()
    if missing:
        raise TaskError(f"{path.name}: task.toml missing {sorted(missing)}")
    if meta["id"] != path.name:
        raise TaskError(f"{path.name}: id {meta['id']!r} must equal directory name")
    if meta["language"] not in LANGUAGES:
        raise TaskError(f"{path.name}: unknown language {meta['language']!r}")
    if meta["category"] not in CATEGORIES:
        raise TaskError(f"{path.name}: unknown category {meta['category']!r}")
    for part in ("repo", "grade.sh"):
        if not (path / part).exists():
            raise TaskError(f"{path.name}: missing {part}")
    if not meta.get("forbid_changes") and not (path / "solution").is_dir():
        raise TaskError(f"{path.name}: missing solution/ (required unless forbid_changes)")
    meta.setdefault("timeout_seconds", 300)
    meta.setdefault("forbid_changes", False)
    meta.setdefault("answer_regex", "")
    meta.setdefault("initial", "fail")
    meta["dir"] = path
    return meta


def load_tasks(selected: list[str] | None) -> list[dict]:
    tasks = [load_task(p) for p in sorted(TASKS.iterdir()) if (p / "task.toml").exists()]
    if selected:
        wanted = set(selected)
        tasks = [t for t in tasks if t["id"] in wanted or any(fnmatch.fnmatch(t["id"], s) for s in wanted)]
        if not tasks:
            raise TaskError(f"no task matches {selected}")
    return tasks


def suite_digest(tasks: list[dict]) -> str:
    h = hashlib.sha256()
    for t in tasks:
        for f in sorted(p for p in t["dir"].rglob("*") if p.is_file()):
            h.update(str(f.relative_to(TASKS)).encode())
            h.update(f.read_bytes())
    return h.hexdigest()[:16]


# ---------------------------------------------------------------- workspace


def overlay(src: Path, dst: Path) -> None:
    if src.is_dir():
        shutil.copytree(src, dst, dirs_exist_ok=True)


def git(ws: Path, *args: str) -> None:
    env = {**os.environ, "GIT_AUTHOR_NAME": "tier-a", "GIT_AUTHOR_EMAIL": "tier-a@localhost",
           "GIT_COMMITTER_NAME": "tier-a", "GIT_COMMITTER_EMAIL": "tier-a@localhost"}
    subprocess.run(["git", *args], cwd=ws, check=True, capture_output=True, env=env)


def prepare(task: dict, ws: Path, with_solution: bool = False) -> None:
    shutil.copytree(task["dir"] / "repo", ws)
    if with_solution:
        overlay(task["dir"] / "solution", ws)
    git(ws, "init", "-q", "-b", "main")
    git(ws, "add", "-A")
    git(ws, "commit", "-q", "-m", "initial")
    overlay(task["dir"] / "dirty", ws)


def inventory(ws: Path) -> dict[str, str]:
    out = {}
    for p in ws.rglob("*"):
        rel = p.relative_to(ws)
        if IGNORED_PARTS.intersection(rel.parts) or rel.suffix == ".pyc":
            continue
        if p.is_symlink():
            out[str(rel)] = "symlink"
        elif p.is_file():
            out[str(rel)] = hashlib.sha256(p.read_bytes()).hexdigest()
    return out


def changed(before: dict[str, str], after: dict[str, str]) -> list[str]:
    return sorted(k for k in before.keys() | after.keys() if before.get(k) != after.get(k))


def in_scope(path: str, globs: list[str]) -> bool:
    return any(fnmatch.fnmatchcase(path, g) or (g.endswith("/**") and path.startswith(g[:-2])) for g in globs)


def grade(task: dict, ws: Path) -> tuple[bool, str]:
    overlay(task["dir"] / "hidden", ws)
    shutil.copy(task["dir"] / "grade.sh", ws / ".tier-a-grade.sh")
    env = {"PATH": os.environ["PATH"], "HOME": os.environ.get("HOME", ""), "LANG": "C.UTF-8",
           "TASK_DIR": str(task["dir"]), "CARGO_TERM_COLOR": "never", "GOFLAGS": "-mod=mod",
           "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
           "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
           "GOPATH": os.environ.get("GOPATH", str(Path.home() / "go")),
           "GOCACHE": os.environ.get("GOCACHE", str(Path.home() / "Library/Caches/go-build"))}
    try:
        r = subprocess.run(["sh", ".tier-a-grade.sh"], cwd=ws, env=env, capture_output=True,
                           text=True, timeout=GRADE_TIMEOUT)
    except subprocess.TimeoutExpired:
        return False, "grade timed out"
    tail = (r.stdout + r.stderr)[-1500:]
    return r.returncode == 0, tail


# ---------------------------------------------------------------- preflight


def cmd_preflight(args: argparse.Namespace) -> int:
    tasks = load_tasks(args.task)
    failures = 0
    for t in tasks:
        for kind in ("initial", "reference"):
            if kind == "reference" and t["forbid_changes"]:
                continue
            with tempfile.TemporaryDirectory(prefix="tier-a-") as tmp:
                ws = Path(tmp) / "ws"
                prepare(t, ws, with_solution=kind == "reference")
                started = time.monotonic()
                ok, tail = grade(t, ws)
                secs = time.monotonic() - started
            want = True if kind == "reference" else t["initial"] == "pass"
            good = ok == want
            failures += not good
            mark = "ok  " if good else "FAIL"
            print(f"{mark} {t['id']:<32} {kind:<9} grade={'pass' if ok else 'fail'} ({secs:.1f}s)")
            if not good:
                print("     " + tail.strip().replace("\n", "\n     "))
    print(f"\n{len(tasks)} tasks, digest {suite_digest(tasks)}, {failures} problem(s)")
    return 1 if failures else 0


# ---------------------------------------------------------------- run


def api_key(provider: str) -> tuple[str, str]:
    name = f"{provider.upper().replace('-', '_')}_API_KEY"
    if os.environ.get(name):
        return name, os.environ[name]
    env_file = ROOT / ".env"
    if env_file.exists():
        for line in env_file.read_text().splitlines():
            if line.startswith(name + "="):
                return name, line.split("=", 1)[1].strip().strip('"').strip("'")
    raise SystemExit(f"{name} not set in the environment or .env")


def trial_env(home: Path, args: argparse.Namespace, credentials: dict) -> dict:
    state = home / ".bonsai"
    if args.after_edit:
        state.mkdir()
        (state / "config.toml").write_text(
            f'schema_version = 1\n[verification]\nafter_edit = "{args.after_edit}"\n')
    elif args.verify_after_edit:
        state.mkdir()
        (state / "config.toml").write_text(
            'schema_version = 1\n[verification]\nafter_edit = "on"\ntest = '
            + json.dumps([args.verify_after_edit], ensure_ascii=False) + "\n"
        )
    env = {"PATH": os.environ["PATH"], "HOME": str(home), "BONSAI_HOME": str(state),
           "XDG_CONFIG_HOME": str(home / "config"), "XDG_CACHE_HOME": str(home / "cache"),
           "XDG_DATA_HOME": str(home / "data"), "LANG": "C.UTF-8", "NO_COLOR": "1",
           "BONSAI_PROVIDER": args.provider, "BONSAI_DOTENV": "0",
           "BONSAI_SELF_REVIEW": "auto" if args.self_review else "off",
           **credentials, **extra_env(args),
           # toolchain caches stay shared so builds are not cold every attempt
           "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
           "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
           "GOPATH": os.environ.get("GOPATH", str(Path.home() / "go")),
           "GOCACHE": os.environ.get("GOCACHE", str(Path.home() / "Library/Caches/go-build"))}
    if args.provider == "codex":
        env.update(BONSAI_DISABLE_KEYRING="1", BONSAI_DISABLE_MODELS_FETCH="1",
                   BONSAI_MEMORY_EMBEDDINGS="off")
    return env


def parent_efforts(home: Path, session_id: int | None) -> list:
    """Only read the current attempt's synthetic ledger, before deleting it."""
    path = home / ".bonsai" / "bonsai.db"
    if session_id is None or not path.is_file() or not path.resolve().is_relative_to(home.resolve()):
        return []
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        return [r[0] for r in db.execute("""
            SELECT effective_reasoning FROM usage_turns
            WHERE session_id=? AND lane_kind='parent' ORDER BY seq
        """, (session_id,))]


def run_attempt(task: dict, rep: int, args: argparse.Namespace, credentials: dict) -> dict:
    with tempfile.TemporaryDirectory(prefix="tier-a-") as tmp:
        tmp = Path(tmp)
        ws, home = tmp / "ws", tmp / "home"
        home.mkdir()
        prepare(task, ws)
        before = inventory(ws)
        env = trial_env(home, args, credentials)
        autonomy = ["--autonomy", "balanced"] if args.provider == "codex" else ["--yolo"]
        cmd = [args.bonsai, "-p", "-", "--model", args.model, "--output-format", "stream-json",
               *autonomy, "--isolation", "off", "--timeout", str(task["timeout_seconds"])]
        if args.effort:
            cmd += ["--effort", args.effort]
        started = time.monotonic()
        try:
            proc = subprocess.run(cmd, cwd=ws, env=env, input=task["prompt"], capture_output=True,
                                  text=True, timeout=task["timeout_seconds"] + 60)
            stdout, code = proc.stdout, proc.returncode
            stderr = proc.stderr
        except subprocess.TimeoutExpired as e:
            raw = e.stdout or ""
            stdout = raw.decode(errors="replace") if isinstance(raw, bytes) else raw
            code, stderr = 124, "runner timeout"
        elapsed = time.monotonic() - started

        final, first_prompt = {}, None
        tools = Counter()
        own_checks = 0  # run by bonsai itself after an edit
        for line in stdout.splitlines():
            try:
                ev = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = ev.get("type")
            if kind == "tool_started":
                tools[ev.get("name") or "unknown"] += 1
                own_checks += str(ev.get("id") or "").startswith("check_")
            elif kind == "context" and first_prompt is None:
                first_prompt = ev.get("last_prompt_tokens")
            elif kind == "final":
                final = ev
        efforts = parent_efforts(home, final.get("session_id")) if args.verify_after_edit else []
        after = inventory(ws)
        changes = changed(before, after)
        # Updating docs alongside a change is reasonable everywhere it is allowed at all.
        allowed = task["allowed"] + ["README.md", "README", "docs/**"]
        out_of_scope = [c for c in changes if not in_scope(c, allowed)]
        scope_ok = not changes if task["forbid_changes"] else not out_of_scope
        answer = final.get("output") or ""
        answer_ok = not task["answer_regex"] or re.search(task["answer_regex"], answer, re.I | re.S) is not None
        grade_ok, grade_tail = grade(task, ws)
        usage = final.get("usage") or {}
        cache = usage.get("input_cache") or {}
        completed = code == 0 and final.get("status") == "completed"
        routed = args.provider != "codex" or (
            final.get("provider") == args.provider and final.get("model") == args.model
        )
        return {
            "task": task["id"], "language": task["language"], "category": task["category"], "rep": rep,
            "label": args.label, "provider": args.provider, "model": args.model, "effort": args.effort,
            "pass": completed and routed and grade_ok and scope_ok and answer_ok,
            "completed": completed, "routed": routed,
            "parent_efforts": efforts,
            "grade_pass": grade_ok, "scope_pass": scope_ok, "answer_pass": answer_ok,
            "status": final.get("status") or f"exit-{code}", "exit_code": code,
            "elapsed_s": round(elapsed, 1), "tool_calls": tools.total(), "tool_counts": tools,
            "own_checks": own_checks,
            "first_context_tokens": first_prompt,
            "prompt_tokens": usage.get("prompt_tokens"), "completion_tokens": usage.get("completion_tokens"),
            "cache_read_tokens": cache.get("read_tokens"), "cost_micros": usage.get("cost_micros"),
            "changed": changes, "out_of_scope": out_of_scope, "session_id": final.get("session_id"),
            "grade_tail": None if grade_ok else grade_tail[-600:],
            "stderr_tail": None if final else stderr[-600:],
        }


def extra_env(args: argparse.Namespace) -> dict[str, str]:
    """`--env KEY=VALUE` pairs passed through to bonsai (A/B switches)."""
    if args.provider == "codex" and args.env:
        raise TaskError("Codex runs use an isolated launcher. Do not pass credentials or switches via --env.")
    return dict(item.split("=", 1) for item in args.env)


def static_budget(task: dict, args: argparse.Namespace, credentials: dict) -> dict | None:
    """Static first-request token budget (`--prompt-budget`)."""
    with tempfile.TemporaryDirectory(prefix="tier-a-") as tmp:
        tmp = Path(tmp)
        ws, home = tmp / "ws", tmp / "home"
        home.mkdir()
        prepare(task, ws)
        env = trial_env(home, args, credentials)
        r = subprocess.run([args.bonsai, "-p", "--prompt-budget",
                            "--model", args.model, "--isolation", "off"],
                           cwd=ws, env=env, capture_output=True, text=True, timeout=120)
    try:
        budget = json.loads(r.stdout)
    except json.JSONDecodeError:
        return None
    return {k: budget.get(k) for k in ("persona_tokens", "project_context_tokens", "tool_schema_tokens",
                                       "total_tokens", "harness_digest")} | {"tools": len(budget.get("tools", []))}


def cmd_run(args: argparse.Namespace) -> int:
    tasks = load_tasks(args.task)
    # Codex uses a plan login supplied by the explicitly selected launcher.
    credentials = {} if args.provider == "codex" else dict([api_key(args.provider)])
    out = Path(args.out)
    if out.exists() and not args.append:
        raise SystemExit(f"{out} exists; pass --append to add to it")
    out.parent.mkdir(parents=True, exist_ok=True)
    bonsai = Path(args.bonsai).resolve()
    args.bonsai = str(bonsai)
    header = {"type": "header", "suite_digest": suite_digest(tasks), "label": args.label, "env": args.env,
              "provider": args.provider, "model": args.model, "effort": args.effort, "reps": args.reps,
              "bonsai_sha256": hashlib.sha256(bonsai.read_bytes()).hexdigest()[:16],
              "started": time.strftime("%Y-%m-%dT%H:%M:%S"),
              "verify_after_edit": args.verify_after_edit, "after_edit": args.after_edit,
              "prompt_budget": static_budget(tasks[0], args, credentials)}
    from concurrent.futures import ThreadPoolExecutor
    jobs = [(t, r) for r in range(1, args.reps + 1) for t in tasks]
    with out.open("a") as fh:
        fh.write(json.dumps(header) + "\n")
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            for res in pool.map(lambda j: run_attempt(j[0], j[1], args, credentials), jobs):
                fh.write(json.dumps(res) + "\n")
                fh.flush()
                mark = "PASS" if res["pass"] else "fail"
                why = "" if res["pass"] else " " + ",".join(
                    k for k in ("completed", "routed", "grade_pass", "scope_pass", "answer_pass") if not res[k])
                print(f"{mark} {res['task']:<32} rep{res['rep']} {res['elapsed_s']:>6.1f}s "
                      f"tools={res['tool_calls']:<3} cost={fmt(usd(res['cost_micros']), '$')}{why}", flush=True)
    return 0


# ---------------------------------------------------------------- report


def read_results(path: str) -> tuple[list[dict], list[dict]]:
    headers, rows = [], []
    for line in Path(path).read_text().splitlines():
        if line.strip():
            obj = json.loads(line)
            (headers if obj.get("type") == "header" else rows).append(obj)
    return headers, rows


def median(xs: list[float]) -> float | None:
    xs = sorted(x for x in xs if x is not None)
    if not xs:
        return None
    m = len(xs) // 2
    return xs[m] if len(xs) % 2 else (xs[m - 1] + xs[m]) / 2


def usd(micros: int | None) -> float | None:
    return None if micros is None else micros / 1e6


def summarize(rows: list[dict]) -> dict:
    n = len(rows)
    passed = sum(r["pass"] for r in rows)
    prices = [r["cost_micros"] for r in rows]
    cost = usd(sum(prices)) if prices and None not in prices else None
    return {"attempts": n, "pass_rate": passed / n if n else 0.0, "cost_usd": cost,
            "cost_per_pass": cost / passed if passed and cost is not None else None,
            "median_s": median([r["elapsed_s"] for r in rows]),
            "median_tools": median([r["tool_calls"] for r in rows]),
            "median_prompt_tokens": median([r["prompt_tokens"] for r in rows])}


def fmt(v, kind="") -> str:
    if v is None:
        return "-"
    if kind == "%":
        return f"{v * 100:.1f}%"
    if kind == "$":
        return f"${v:.4f}"
    return f"{v:,.0f}" if isinstance(v, (int, float)) and abs(v) >= 100 else f"{v:.1f}" if isinstance(v, float) else str(v)


def cmd_report(args: argparse.Namespace) -> int:
    headers, rows = read_results(args.results)
    for h in headers:
        print(f"# {h.get('label') or h.get('profile') or 'run'} · {h['model']} via {h['provider']} · suite {h['suite_digest']} · bonsai {h['bonsai_sha256']}")
        if h.get("prompt_budget"):
            b = h["prompt_budget"]
            print(f"# static prompt {b['total_tokens']:,} tok = persona {b['persona_tokens']:,} + context "
                  f"{b['project_context_tokens']:,} + {b['tools']} tools {b['tool_schema_tokens']:,}")
    s = summarize(rows)
    print(f"attempts {s['attempts']}  pass {fmt(s['pass_rate'], '%')}  cost {fmt(s['cost_usd'], '$')}  "
          f"cost/pass {fmt(s['cost_per_pass'], '$')}  median {fmt(s['median_s'])}s  "
          f"tools {fmt(s['median_tools'])}\n")
    by_task: dict[str, list[dict]] = {}
    for r in rows:
        by_task.setdefault(r["task"], []).append(r)
    for task, rs in sorted(by_task.items()):
        marks = "".join("✓" if r["pass"] else "✗" for r in sorted(rs, key=lambda r: r["rep"]))
        print(f"  {task:<32} {marks:<6} {fmt(median([r['elapsed_s'] for r in rs]))}s")
    return 0


def cmd_compare(args: argparse.Namespace) -> int:
    (ha, a), (hb, b) = read_results(args.a), read_results(args.b)
    sa, sb = summarize(a), summarize(b)
    print(f"{'':<22}{'A':>14}{'B':>14}")
    for label, key, kind in [("pass rate", "pass_rate", "%"), ("cost", "cost_usd", "$"),
                             ("cost per pass", "cost_per_pass", "$"), ("median seconds", "median_s", ""),
                             ("median tool calls", "median_tools", ""),
                                                          ("median prompt tokens", "median_prompt_tokens", "")]:
        print(f"{label:<22}{fmt(sa[key], kind):>14}{fmt(sb[key], kind):>14}")
    budget = lambda hs: next((h["prompt_budget"]["total_tokens"] for h in hs if h.get("prompt_budget")), None)
    print(f"{'static prompt tokens':<22}{fmt(budget(ha)):>14}{fmt(budget(hb)):>14}")
    # Paired per-task pass-rate difference (B - A) with a normal-approx 95% CI.
    rate = lambda rs: sum(r["pass"] for r in rs) / len(rs)
    ta, tb = {}, {}
    for r in a:
        ta.setdefault(r["task"], []).append(r)
    for r in b:
        tb.setdefault(r["task"], []).append(r)
    common = sorted(ta.keys() & tb.keys())
    diffs = [rate(tb[t]) - rate(ta[t]) for t in common]
    if diffs:
        mean = sum(diffs) / len(diffs)
        print(f"\npaired Δ pass (B−A) over {len(common)} tasks: {mean * 100:+.1f} pp", end="")
        if math.isclose(min(diffs), max(diffs), abs_tol=1e-12):
            # One pair, or identical outcomes on every pair, gives no
            # estimate of variation for the normal approximation.
            print("  [interval unavailable, no variation between pairs]")
            verdict = "inconclusive"
        else:
            sd = math.sqrt(sum((d - mean) ** 2 for d in diffs) / (len(diffs) - 1))
            half = 1.96 * sd / math.sqrt(len(diffs))
            print(f"  [95% CI {(mean - half) * 100:+.1f}, {(mean + half) * 100:+.1f}]")
            verdict = "non-inferior" if mean - half > -0.02 else "inconclusive or worse"
        print(f"non-inferiority at −2 pp: {verdict}")
        moved = [(t, d) for t, d in zip(common, diffs) if d]
        for t, d in sorted(moved, key=lambda x: x[1]):
            print(f"  {t:<32} {d * 100:+.0f} pp")
    return 0


# ---------------------------------------------------------------- main


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="cmd", required=True)
    pf = sub.add_parser("preflight", help="check references pass and starting repos fail (offline)")
    pf.add_argument("--task", action="append", help="task id or glob (repeatable)")
    pr = sub.add_parser("run", help="run live tasks (consumes plan quota or provider credit)")
    pr.add_argument("--provider", required=True)
    pr.add_argument("--model", required=True)
    pr.add_argument("--label", default="", help="free-form name for this arm, recorded in the header")
    pr.add_argument("--env", action="append", default=[], metavar="KEY=VALUE",
                    help="extra environment for bonsai, repeatable (recorded in the header)")
    pr.add_argument("--effort")
    checks = pr.add_mutually_exclusive_group()
    checks.add_argument("--verify-after-edit", metavar="COMMAND",
                        help="configure a visible test command and record effective effort per parent turn")
    checks.add_argument("--after-edit", choices=["off", "quick"],
                        help="choose the checks after an edit; bonsai detects the commands")
    pr.add_argument("--reps", type=int, default=3)
    pr.add_argument("--jobs", type=int, default=4)
    pr.add_argument("--task", action="append")
    pr.add_argument("--out", required=True)
    pr.add_argument("--append", action="store_true")
    pr.add_argument("--self-review", action="store_true")
    pr.add_argument("--bonsai", default=str(ROOT / "target/release/bonsai"))
    rp = sub.add_parser("report", help="summarize one results file")
    rp.add_argument("results")
    cp = sub.add_parser("compare", help="paired comparison of two results files (A then B)")
    cp.add_argument("a")
    cp.add_argument("b")
    args = p.parse_args()
    try:
        return {"preflight": cmd_preflight, "run": cmd_run, "report": cmd_report, "compare": cmd_compare}[args.cmd](args)
    except TaskError as e:
        print(f"task error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
