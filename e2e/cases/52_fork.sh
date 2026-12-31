#!/usr/bin/env bash
# /fork continues from an earlier prompt in a new session with its own files.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "52_fork: branch a session and move between both"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
git init -q -b main
printf 'committed\n' > notes.txt
git add notes.txt
git -c user.name=Test -c user.email=test@example.invalid commit -qm start
printf 'uncommitted\n' > draft.txt
requests="$E2E_EVIDENCE/requests.jsonl"
: > "$requests"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
SCRIPT.clear()
SCRIPT.update({n: (f"Model reply {n}.", []) for n in range(1, 6)})
with BatchingServer(("127.0.0.1", 0), requests) as server:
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

tui_start 130 36 "Choose what this project may do" keep || e2e_done
tui_keys Enter
expect_meta "the project is trusted" "Coding ·"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "/fork" Enter
expect "nothing to fork yet" "No turn checkpoints are available"
tui_keys "Plant an oak" Enter
expect "first answer" "Model reply 1."
tui_keys "Plant a birch" Enter
expect "second answer" "Model reply 2."
tui_keys "/fork" Enter
expect "fork picker" "Fork from before a prompt"
expect "newest prompt is selected" "> Plant a birch"
expect "effect is explained" "Opens a new session on a copy of your current files."
tui_keys Down
expect "arrows choose an earlier prompt" "> Plant an oak"
tui_keys Escape
expect_gone "Esc closes the picker" "Fork from before a prompt"
tui_keys "/fork" Enter
expect "fork picker again" "Fork from before a prompt"
tui_keys Enter
expect "Bonsai reopens in the fork" "Fork of session #1. /resume 1 goes back."
expect "earlier answer is kept" "Model reply 1."
expect_input "the selected prompt is back for editing" "Plant a birch"
expect "a new fork is not called interrupted" "#2 completed"
tui_keys C-u
forbid "the selected prompt is left out" "Plant a birch"

tui_keys "!cat draft.txt; touch only-in-fork" Enter
expect "uncommitted files are copied" "uncommitted"
for _ in {1..40}; do
  fork_file="$(find "$E2E_BONSAI_HOME" -name only-in-fork 2>/dev/null | head -1)"
  [ -n "$fork_file" ] && break
  sleep 0.1
done
[ -n "$fork_file" ] && _pass "the fork writes in its own worktree" || _fail "no file in the fork worktree"
[ -e only-in-fork ] && _fail "the fork changed the project" || _pass "the project is untouched"
tui_keys "Plant a maple" Enter
expect "the fork continues" "Model reply 3."
if python3 - "$requests" <<'PY'
import json, sys
second, fork = [json.loads(line)["messages"] for line in open(sys.argv[1])][1:3]
# Trust now activates Git in this process. Its volatile state follows
# each prompt and must describe the right checkout, not shared history.
for messages, prompt, branch in [(second, "Plant a birch", "main"), (fork, "Plant a maple", "none (detached HEAD)")]:
    assert messages[-2]["role"] == "user" and messages[-2]["content"] == prompt
    state = messages[-1]
    assert state["role"] == "user" and state["content"].startswith("Harness note: Bonsai runtime state")
    assert f"- git branch: {branch}" in state["content"].splitlines()
shared = second[1:-2]
assert shared[-2]["content"] == "Plant an oak" and shared[-1]["content"] == "Model reply 1."
assert fork[1 : 1 + len(shared)] == shared, "the shared history changed"
assert "Plant a birch" not in json.dumps(fork)
assert 'source="user shell command"' in fork[-3]["content"] and "uncommitted" in fork[-3]["content"]
PY
then _pass "the provider gets the same earlier history"
else _fail "the forked request is wrong"; fi

tui_keys "/resume 1" Enter
expect "Bonsai reopens in the parent" "Resumed session #1."
expect "the parent kept its history" "Model reply 2."
forbid "the fork's turn stays in the fork" "Model reply 3."
tui_keys "/sessions" Enter
expect "the list names the parent" "fork of #1"
tui_keys Enter
expect "the list opens the fork" "Fork of session #1."
expect "the fork kept its turn" "Model reply 3."
tui_quit
e2e_done
