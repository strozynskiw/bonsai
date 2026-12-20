#!/usr/bin/env bash
# Opt-in latency measurement. Build the release binary first, outside timed samples.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
BONSAI_BIN="${CARGO_TARGET_DIR:-$E2E_REPO_ROOT/target}/release/bonsai"
[ -x "$BONSAI_BIN" ] || { echo "Run cargo build --release --locked first" >&2; exit 1; }
e2e_begin "large_terminal: key to PTY output"
E2E_ASSERT_TRIES=80
provider_ready="$E2E_HOME/provider-url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$provider_ready" "$E2E_HOME/requests.jsonl" <<'PY' &
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
SCRIPT.clear()
for turn in range(1, 11):
    text = "\n\n".join(f"**Case {idx}** — Verify that a padded value is accepted and invalid input returns None. Use `parse()`." for idx in range(50))
    SCRIPT[turn] = (f"{text}\n\nFinished batch {turn}.", [])
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..80}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "mock provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
measure() {
  python3 "$E2E_LIB_DIR/tests/terminal_latency.py" "$TMUX_BIN" "$E2E_SOCK" "$E2E_SESSION" "$E2E_HOME" "$E2E_EVIDENCE" "$1" || _fail "$1 latency measurement"
}
tui_start 180 55 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model is active" "Coding · mock-model"
measure short
for batch in {1..10}; do
  tui_keys "Describe case batch $batch" Enter
  expect "loaded batch $batch" "Finished batch $batch."
  [ "$E2E_FAIL" -eq 0 ] || e2e_done
done
expect_meta "last batch finished" "● Coding"
measure long
echo "Measurements in $E2E_EVIDENCE/latency.csv"
tui_quit
e2e_done
