#!/usr/bin/env bash
# `!command` runs in the shell through the bash tool, without a model turn.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "50_shell_command: run a ! command from the composer"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
git init -q -b test/shell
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

expect_requests() { # <desc> <count>
  local got
  got="$(wc -l < "$requests" | tr -d ' ')"
  if [ "$got" -eq "$2" ]; then _pass "$1"; else _fail "$1 — $got model requests, not $2"; fi
}

tui_start 120 32 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"

# A lone ! shows the cue, runs nothing and stays.
tui_keys "!"
expect "title cue" "╭Shell command"
expect "prompt cue" "\$ !"
expect "key hint" "run in shell"
tui_keys Enter
expect "lone ! explains itself" "Type a command after !"
expect "lone ! stays" "\$ !"

printf '%s\n' shell-42 > answer.txt
tui_keys "cat answer.txt" Enter
expect "output in a card" "shell-42"
expect_input "composer is empty again" "Ask the agent"
expect_requests "no model call for a command" 0

# The next message carries the output as untrusted data.
tui_keys "what did it print" Enter
expect "model turn" "Model reply 1."
if grep -q 'user shell command' "$requests" && grep -q 'shell-42' "$requests"; then
  _pass "output joins the next turn"
else
  _fail "output is missing from the next request"
fi

# Esc stops the process and keeps a draft typed meanwhile.
tui_keys "!touch started; sleep 4; touch finished" Enter
expect "stop hint" "stop command"
for _ in {1..40}; do [ -f started ] && break; sleep 0.1; done
[ -f started ] && _pass "command started" || _fail "command never started"
tui_keys "!ls"
tui_keys Enter
expect "second command waits" "Your draft is kept"
tui_keys Escape
expect "back to idle" "run in shell"
expect "draft survives Esc" "\$ !ls"
sleep 4.5
[ -f finished ] && _fail "Esc left the process running" || _pass "Esc stopped the process"
expect_requests "a busy ! draft is never sent" 1
tui_keys Escape
expect_input "Esc now clears the draft" "Ask the agent"

# The approval gate is the bash tool's own.
tui_keys "/autonomy ask" Enter
tui_keys "!touch approved" Enter
expect "approval before execution" "╭Permission"
[ -f approved ] && _fail "ran before approval" || _pass "waits for approval"
tui_keys d
expect_input "denied and idle" "Ask the agent"
[ -f approved ] && _fail "ran after denial" || _pass "denied command did not run"

# Plan mode keeps its read-only shell.
tui_keys BTab
expect_meta "plan agent" "Planning"
tui_keys "!touch planned" Enter
sleep 1
[ -f planned ] && _fail "plan mode wrote a file" || _pass "plan mode refuses a write"
expect_requests "still no extra model call" 1

tui_keys "/keys" Enter
expect "listed in /keys" "! at the start"
e2e_done
