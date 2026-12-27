#!/usr/bin/env bash
# /batch turns a goal into tasks, runs them in worktrees after a go, and leaves
# one combined result for /finish.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "57_batch: a goal split across agents comes back as one change"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
git init -q -b main
git config user.name Test
git config user.email test@example.invalid
printf 'trees\n' > index.txt
git add .
git commit -qm start
requests="$E2E_EVIDENCE/requests.jsonl"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import json, sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

TASKS = {"maple": 10, "birch": 20, "index": 30, "check": 40}


class SplitServer(BatchingServer):
    """Three writers and one final check that needs no edits."""

    def record_request(self, payload):
        super().record_request(payload)
        messages = payload["messages"]
        done = sum(message["role"] == "tool" for message in messages)
        text = json.dumps(messages)
        for task, first in TASKS.items():
            if f"Your task is '{task}'" in text:
                return first + done
        return 1 + min(done, 1)


def call(name, **arguments):
    return ("", [{"name": name, "arguments": json.dumps(arguments)}])


def task(name, file, after=()):
    return {"id": name, "text": f"Write {file}", "files": [file], "depends_on": list(after)}


ready, requests = map(Path, sys.argv[1:])
requests.write_text("")
SCRIPT.clear()
SCRIPT[1] = call(
    "plan_replace_draft",
    title="Plant the grove",
    episode_action="new_topic",
    sections=[{"heading": "Implementation details", "body": "One file for each tree."}],
    tasks=[
        task("maple", "maple.txt"),
        task("birch", "birch.txt"),
        task("index", "index.txt", ["maple", "birch"]),
        {"id": "check", "text": "Check the index", "files": ["index.txt"], "depends_on": ["index"]},
    ],
)
SCRIPT[2] = ("Four tasks are ready for review.", [])
for name in ("maple", "birch"):
    SCRIPT[TASKS[name]] = call("write", path=f"{name}.txt", content=f"{name}\n")
    SCRIPT[TASKS[name] + 1] = (f"The {name} is planted.", [])
SCRIPT[30] = call("read", path="index.txt")
SCRIPT[31] = call("write", path="index.txt", content="trees\nmaple\nbirch\n")
SCRIPT[32] = ("The index lists both.", [])
SCRIPT[40] = call("read", path="index.txt")
SCRIPT[41] = ("Both trees are listed.", [])
with SplitServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$ready" ] && break
  sleep 0.05
done
[ -s "$ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$ready")"

recovery() { BONSAI_HOME="$E2E_BONSAI_HOME" "$BONSAI_BIN" recovery "$@"; }

tui_start 120 40 "Choose what this project may do" keep || e2e_done
tui_keys Enter
expect_meta "the project is trusted" "Coding ·"
# Trust applies from the next launch.
tui_quit || e2e_done
tui_start 120 40 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"

tui_keys "/batch Plant two trees" Enter
expect "the planner drafts the tasks" "Plant the grove"
expect_meta "the plan waits for review" "Planning ·"
sleep 0.5
[ -z "$(recovery list | grep "task ")" ] \
  && _pass "no agent has started" || _fail "agents started without a go"

tui_keys "go" Enter
expect "the results come together" "Combined the results of"
[ -z "$(git status --porcelain)" ] \
  && _pass "the project is unchanged" || _fail "an agent changed the project"
[ "$(recovery list | grep -c "merged.*task ")" = 3 ] \
  && _pass "each task's result stays readable" || _fail "results: $(recovery list)"

tui_keys "/finish" Enter
expect "the combined result can be committed" "maple.txt"
tui_keys Enter
expect "and is" "Committed 3 files"
branch="$(git for-each-ref --format='%(refname:short)' refs/heads | grep -v '^main$')"
[ "$(git show "${branch:-main}:index.txt")" = "$(printf 'trees\nmaple\nbirch')" ] \
  && [ "$(git show "${branch:-main}:birch.txt")" = birch ] \
  && _pass "one commit holds the work of all three" || _fail "the commit is incomplete"
[ -z "$(git for-each-ref refs/bonsai)" ] \
  && _pass "nothing else is left behind" || _fail "left: $(git for-each-ref refs/bonsai)"
tui_quit || e2e_done
E2E_BONSAI_ARGS=(--continue)
tui_start 140 48 "Coding ·" || e2e_done
tui_keys BTab
expect_meta "resume the plan" "Planning ·"
expect "the check is done even without a diff" "[x] Check the index"
tui_quit || e2e_done
e2e_done
