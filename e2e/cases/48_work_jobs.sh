#!/usr/bin/env bash
# A job that finishes during inspection stays readable until an explicit refresh.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "48_work_jobs: inspect background work"

mkdir -p "$E2E_HOME/grove/src"
cd "$E2E_HOME/grove" || exit 1
git init -q -b fix/parser-tabs
requests="$E2E_EVIDENCE/requests.jsonl"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import json
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
SCRIPT.clear()
SCRIPT.update({
    1: ("", [{"name": "bash", "arguments": json.dumps({"command": "sh check.sh", "run_in_background": True})}]),
    2: ("Fixture started.", []),
})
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

cat > check.sh <<'SCRIPT'
echo "Fixture waiting"
i=0
while [ "$i" -lt 300 ]; do
  i=$((i + 1))
  if test -f release; then echo "Parser passed"; exit 0; fi
  sleep 0.1
done
exit 1
SCRIPT
tui_start 104 26 "Welcome to Bonsai" keep || e2e_done
tui_keys Enter End Enter End Enter
expect "onboarding trust" "Choose workspace trust"
tui_keys Home Enter
expect "trust recorded" "Choose a sandbox posture"
tui_keys Escape

tui_quit || e2e_done
tui_start 104 26 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Run sh check.sh in the background." Enter
expect "approval before running" "Allow this command"
tui_keys a
expect "mock response" "Fixture started."
expect "job has output" "Fixture waiting"
expect "sidebar tracks running jobs" "Background · 1"
tui_keys "Draft intact" F9
expect "jobs visible without opening tasks first" "Jobs 1"
tui_keys End Enter
expect "review opens directly at output" "Fixture waiting"
expect "job details" "Job snapshot"
expect "captured running" "Status: running"
touch release
expect "completion delivered" "completed"
expect "update indicated" "Session updated"
expect "reader remains frozen" "Status: running"
forbid "new output did not move the cursor" "Parser passed"
tui_keys Escape
expect "refresh hint" "F5 refresh"
tui_keys F5
expect "same job stays selected" "[Jobs 1]"
tui_keys Enter
expect "fresh result" "Status: succeeded"
expect "fresh tail" "Parser passed"
tui_keys Escape
tui_keys Escape
expect_input "draft survives" "Draft intact"
forbid "finished job leaves running count" "Background · 1"
tui_keys C-u
tui_keys "/work" Enter
expect "slash command includes jobs" "Jobs 1"
tui_keys Escape
tui_quit
e2e_done
