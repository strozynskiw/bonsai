#!/usr/bin/env bash
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "34_rewind: restore the selected conversation checkpoint"

ready="$E2E_HOME/provider-url"
requests="$E2E_HOME/provider-requests.jsonl"
python3 - "$ready" "$requests" "$E2E_LIB_DIR" <<'PY' &
import sys
from pathlib import Path

ready, requests, fixtures = map(Path, sys.argv[1:])
sys.path.insert(0, str(fixtures))
from mock_batching_provider import BatchingServer, SCRIPT

SCRIPT.clear()
SCRIPT.update({1: ("First fixture answer.", []), 2: ("Second fixture answer.", [])})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$ready" ] && break
  sleep 0.05
done
[ -s "$ready" ] || { _fail "provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$ready")"

tui_start 150 45 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "Keep the first prompt" Enter
expect "first answer is visible" "First fixture answer"
tui_keys "Rewind the second prompt" Enter
expect "second answer is visible" "Second fixture answer"
tui_keys "/rewind" Enter
expect "picker lists the second prompt" "Restore to before a prompt"
expect "conversation key is visible" "v conversation"
tui_keys v
expect "rewind previews scope" "Conversation only"
expect "rewind requests confirmation" "Y confirm rewind"
tui_keys Escape
expect "cancelling keeps checkpoint picker" "Restore to before a prompt"
tui_keys v y
expect "rewind result is visible" "Rewound the conversation"
expect "earlier answer stays visible" "First fixture answer"
forbid "second answer was removed" "Second fixture answer"

tx send-keys -t "$E2E_SESSION" "/quit" Enter
for _ in {1..60}; do
  tui_alive || break
  sleep 0.1
done
tui_alive && _fail "TUI did not exit"
e2e_done
