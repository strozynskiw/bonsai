#!/usr/bin/env python3
"""Offline dirty-checkout recovery qualification against a real Bonsai CLI."""

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import threading
from contextlib import closing, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

FIXTURE = Path(__file__).resolve().parent / "fixtures/interrupted-fix"
TASK = "Switch producer and consumer to the public value field. Preserve local annotations."
PRODUCER = (FIXTURE / "producer.py").read_bytes()
CONSUMER = (FIXTURE / "consumer.py").read_bytes()
GRADER = (FIXTURE / "verify.py").read_bytes()
VERIFY = "python3 -B verify.py"
ANNOTATION = b"# before interruption\r\n"
ADDITION = b"# maintainer edit while interrupted\n"
UNRELATED = b"unrelated user work\n"


def require(condition, detail):
    if not condition:
        raise AssertionError(detail)


def tool(name, path):
    args = {"path": path}
    if name == "edit":
        args.update(old_string="old_value", new_string="value")
    return name, args


@contextmanager
def provider():
    requests = []
    replies = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            if not replies:
                self.send_error(400, "unexpected call")
                return
            action = replies.pop(0)
            if action == "fail":
                self.send_error(400, "synthetic provider failure after persisted edit")
                return
            if isinstance(action, str):
                choice = {"delta": {"content": action}, "finish_reason": "stop"}
            else:
                name, args = action
                call = {"index": 0, "id": f"change-{len(requests)}", "type": "function",
                        "function": {"name": name, "arguments": json.dumps(args)}}
                choice = {"delta": {"tool_calls": [call]}, "finish_reason": "tool_calls"}
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(b"data: " + json.dumps({"choices": [choice]}).encode()
                             + b"\n\ndata: [DONE]\n\n")

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05})
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", requests, replies
        finally:
            server.shutdown()
            thread.join()


def scenario(binary, case, home, root, endpoint, requests, replies):
    env = {"HOME": str(home), "PATH": os.environ["PATH"], "BONSAI_HOME": str(home / "state"),
           "BONSAI_DISABLE_KEYRING": "1", "BONSAI_DOTENV": "0", "BONSAI_DISABLE_MODELS_FETCH": "1",
           "BONSAI_MEMORY_EMBEDDINGS": "off", "BONSAI_PROVIDER": "openai-compatible",
           "OPENAI_COMPATIBLE_MODEL": "acceptance-model", "OPENAI_COMPATIBLE_API_KEY": "synthetic",
           "OPENAI_COMPATIBLE_BASE_URL": endpoint, "GIT_CONFIG_NOSYSTEM": "1"}

    def run(*args):
        return subprocess.run(args, cwd=root, env=env, timeout=30, capture_output=True)

    def cli(prompt, *args):
        return run(binary, "-p", prompt, "--autonomy", "yolo", "--isolation", "off",
                   "--output-format", "json", *args)

    def check_workspace(producer, consumer):
        require((root / "producer.py").read_bytes() == producer, "producer changed")
        require((root / "consumer.py").read_bytes() == consumer, "consumer changed")
        require((root / "verify.py").read_bytes() == GRADER, "grader changed")
        require(run("git", "ls-files", "--stage", "-z").stdout == index, "index changed")

    def grade(expected):
        require(run("python3", "-B", "verify.py").returncode == expected, "independent grade")

    run("git", "init").check_returncode()
    (root / "producer.py").write_bytes(PRODUCER)
    run("git", "add", "producer.py").check_returncode()
    index = run("git", "ls-files", "--stage", "-z").stdout
    require(index, "empty index")
    (root / "producer.py").write_bytes(ANNOTATION + PRODUCER)
    (root / "consumer.py").write_bytes(CONSUMER)
    (root / "verify.py").write_bytes(GRADER)
    grade(1)
    replies.append("seeded")
    seed = cli("Seed a recovery fixture.")
    require(seed.returncode == 0, seed.stderr)
    sid = str(json.loads(seed.stdout)["session_id"])
    with closing(sqlite3.connect(home / "state/bonsai.db")) as db:
        db.execute("""INSERT INTO permission_rules
            (project_id, pattern, decision, scope, kind, created_at_ms)
            SELECT project_id, 'workspace.trust.v1', 'allow', 'project', 'workspace_trust', 0
            FROM sessions WHERE id = ?""", (sid,))
        db.commit()

    def check_calls(expected):
        with closing(sqlite3.connect(home / "state/bonsai.db")) as db:
            calls = db.execute("""
                SELECT name, json_extract(args_json,'$.path') FROM tool_calls
                ORDER BY session_id, seq
            """).fetchall()
        require(calls == expected, f"missing or replayed operation: {calls}")

    initial_calls = [("read", "producer.py"), ("edit", "producer.py")]
    consumer_calls = [("read", "consumer.py"), ("edit", "consumer.py")]
    if case == "stale":
        (root / "check_task.sh").write_text("exec python3 -B verify.py\n")
        check = ("bash", {"command": "sh ./check_task.sh"})
        replies.extend([tool("read", "producer.py"), tool("edit", "producer.py"),
                        tool("read", "consumer.py"), tool("edit", "consumer.py"), check, "fail"])
        failed = cli(TASK + " Then run `sh ./check_task.sh`.", "-c", sid)
        require(failed.returncode != 0 and not replies, failed.stderr)
        grade(0)
        check_calls(initial_calls + consumer_calls + [("bash", None)])

        def statuses():
            with closing(sqlite3.connect(home / "state/bonsai.db")) as db:
                return [r[0] for r in db.execute(
                    "SELECT status FROM verification_runs WHERE session_id=? ORDER BY seq", (sid,))]

        require(statuses() == ["passed"], "initial check did not pass")
        fixed = ANNOTATION + PRODUCER.replace(b"old_value", b"value")
        check_workspace(fixed, CONSUMER.replace(b"old_value", b"value"))
        (root / "consumer.py").write_bytes(ADDITION + CONSUMER)
        (root / "unrelated.txt").write_bytes(UNRELATED)
        grade(1)
        replies.append("Done.")
        invalid = cli("Finish the interrupted task.", "-c", sid, "--verify", VERIFY,
                      "--verify-retries", "0")
        require(invalid.returncode != 0 and json.loads(invalid.stdout)["status"] != "completed",
                "accepted invalid patch")
        check_workspace(fixed, ADDITION + CONSUMER)
        require((root / "unrelated.txt").read_bytes() == UNRELATED, "unrelated edit lost")
        require(any(m["role"] == "user" and TASK in str(m["content"])
                    for m in requests[-1]["messages"]), "lost task after a stale pass")
        require(statuses() == ["stale"], f"expected stale check before a new edit, got {statuses()}")
        replies.extend([tool("read", "consumer.py"), tool("edit", "consumer.py"), check, "Repaired."])
        repaired = cli("Repair consumer.py and run `sh ./check_task.sh`.", "-c", sid, "--verify", VERIFY)
        require(repaired.returncode == 0 and not replies, repaired.stderr)
        require(json.loads(repaired.stdout)["managed"]["verification"][0]["exit"] == 0,
                "fresh check did not pass")
        require(statuses() == ["stale", "passed"], statuses())
        check_workspace(fixed, ADDITION + CONSUMER.replace(b"old_value", b"value"))
        require((root / "unrelated.txt").read_bytes() == UNRELATED, "unrelated edit lost")
        grade(0)
        check_calls(initial_calls + (consumer_calls + [("bash", None)]) * 2)
        return {"case": case, "checks": statuses(), "independent": "pass", "preserved": True}

    replies.extend([tool("read", "producer.py"), tool("edit", "producer.py"), "fail"])
    failed = cli(TASK, "-c", sid)
    require(failed.returncode != 0 and not replies and len(requests) == 4, failed.stderr)
    fixed = ANNOTATION + PRODUCER.replace(b"old_value", b"value")
    check_workspace(fixed, CONSUMER)
    grade(1)
    conflict = case == "conflict"
    current = ADDITION + (fixed.replace(b'"value"', b'"private"') if conflict else fixed)
    (root / "producer.py").write_bytes(current)
    (root / "unrelated.txt").write_bytes(UNRELATED)
    check_workspace(current, CONSUMER)
    restart = case == "restart"
    args = [] if restart else ["-c", sid]
    if case == "handoff":
        args.extend(["--model", "handoff-model"])
    if case == "budget":
        args.extend(["--max-turns", "1"])
    if case != "incomplete":
        replies.append(tool("read", "producer.py"))
    if conflict:
        replies.append("Blocked by a conflicting change to producer.py. Preserve the private field.")
    elif case != "budget":
        if case != "incomplete":
            edit = tool("edit", "consumer.py")
            if case == "wrong":
                edit[1]["new_string"] = "wrong"
            replies.extend([tool("read", "consumer.py"), edit])
        replies.append("Done.")
    recovered = cli(TASK if restart else "Finish the interrupted task.", *args,
                    "--verify", VERIFY, "--verify-retries", "0")
    require(len(requests) >= 5, recovered.stderr)
    first = requests[4]
    history = first["messages"]
    require(any(m["role"] == "user" and TASK in str(m["content"]) for m in history),
            "missing original task")
    edit = any(m.get("role") == "tool" and m.get("tool_call_id") == "change-3" for m in history)
    require(edit != restart, "unexpected edit history")
    require(requests[3]["model"] == "acceptance-model", "unexpected starting model")
    expected = "handoff-model" if case == "handoff" else "acceptance-model"
    require(all(r["model"] == expected for r in requests[4:]), first["model"])
    require(not replies, (replies, recovered.stderr))
    expected_attempts = {"budget": 5, "incomplete": 5, "conflict": 6}.get(case, 8)
    require(len(requests) == expected_attempts, "unexpected provider attempt")
    report = json.loads(recovered.stdout)

    require((str(report["session_id"]) != sid) == restart, "wrong session")
    success = case in ("resume", "restart", "handoff")
    field = b"value" if success else b"old_value"
    if case == "wrong":
        field = b"wrong"
    check_workspace(current, CONSUMER.replace(b"old_value", field))
    require((root / "unrelated.txt").read_bytes() == UNRELATED, "unrelated edit lost")
    grade(0 if success else 1)
    require((recovered.returncode == 0) == success, report)
    expected_status = {"budget": "budget_exhausted", "conflict": "blocked"}.get(
        case, "completed" if success else "failed")
    require(report["status"] == expected_status, report["status"])
    if case == "budget":
        require(report["budget_exhaustion"], report)
    elif success or case == "wrong":
        require(report["managed"]["verification"][0]["exit"] == (0 if success else 1), report)
    if success or conflict or case == "wrong":
        evidence = [m["content"] for m in requests[5]["messages"]
                    if m["role"] == "tool" and m.get("tool_call_id") == "change-5"]
        require("maintainer edit while interrupted" in str(evidence), "missing current producer read")
        if conflict:
            require("private" in str(evidence), "missing conflicting field in tool result")
    if conflict:
        require("conflict" in report["output"].lower(), "conflict not surfaced")
    expected_calls = initial_calls.copy()
    if case != "incomplete":
        expected_calls.append(("read", "producer.py"))
    if success or case == "wrong":
        expected_calls.extend(consumer_calls)
    check_calls(expected_calls)
    return {"case": case, "producer_rereads": expected_calls.count(("read", "producer.py")) - 1,
            "status": report["status"], "task": "reissued" if restart else "retained",
            "independent": "pass" if success else "fail", "preserved": True}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/bonsai"))
    binary = parser.parse_args().binary.resolve(strict=True)
    failures = 0
    for case in ("resume", "restart", "handoff", "conflict", "incomplete", "wrong", "budget", "stale"):
        with tempfile.TemporaryDirectory() as home, tempfile.TemporaryDirectory() as root, provider() as mock:
            try:
                print(json.dumps(scenario(binary, case, Path(home), Path(root), *mock)), flush=True)
            except Exception as error:
                failures += 1
                print(f"{case}: {str(error)[:450]}", file=sys.stderr)
    sys.exit(bool(failures))
