#!/usr/bin/env bash
# Compare saved verification inputs without executing the check again.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "47_check_inputs: historical verification and local changes"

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
    1: ("", [{"name": "bash", "arguments": json.dumps({"command": "sh check.sh"})}]),
    2: ("Local check finished.", []),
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

mkdir -p .bonsai
cat > .bonsai/config.toml <<'CONFIG'
schema_version = 1
[verification]
test = ["sh check.sh"]
CONFIG
echo 'fn main() {}' > src/main.rs
echo 'run.log' > .gitignore
cat > check.sh <<'SCRIPT'
echo ran >> run.log
echo "Parser fixture passed"
SCRIPT
git add .gitignore .bonsai/config.toml check.sh src/main.rs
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
tui_keys "/test" Enter
expect "approval before running" "Allow this command"
tui_keys a
expect "mock response" "Local check finished"
expect "verification settled" "Checks passed on"
before="$(wc -l < "$requests")"
tui_keys F9
expect "checks section" "Checks 1"
tui_keys Enter
expect "delivery recorded" "Inputs matched at delivery"
expect "no automatic inspection" "Current workspace unverified"
expect "output preview" "Recorded output"
tui_keys b
expect "inputs match now" "Inputs matched at 20"
echo '// edited' >> src/main.rs
tui_keys b
expect "inputs changed" "Inputs differed at"
expect "historical result stays visible" "Inputs matched at delivery"
tui_keys o
expect "retained output" "Parser fixture passed"
forbid "no duplicate preview" "Selected source"
tui_keys Escape
tui_keys Escape
tui_keys Escape
if [ "$before" = "$(wc -l < "$requests")" ] && [ "$(cat run.log)" = ran ]; then
  _pass "inspection issued no provider requests or additional checks"
else
  _fail "unexpected provider request or check count"
fi
tui_quit
e2e_done
