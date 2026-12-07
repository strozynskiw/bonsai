#!/usr/bin/env bash
# Rich plan tasks must reach the real canvas and survive restarting it.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "37_plan_graph: task status and dependency metadata"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_EVIDENCE/provider-requests.jsonl"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$provider_ready" "$provider_requests" <<'PY' &
import json
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
draft = {"title": "Parser graph", "episode_action": "new_topic",
         "sections": [{"heading": "Implementation details", "body": "Implement src/parser.rs, then test it."}], "tasks": [
    {"id": "wire", "text": "Build parser", "status": "in_progress", "files": ["src/parser.rs"]},
    {"id": "test", "text": "Test parser", "depends_on": ["wire"]},
]}
SCRIPT.clear()
SCRIPT.update({
    1: ("", [{"name": "plan_replace_draft", "arguments": json.dumps(draft)}]),
    2: ("Plan graph ready.", []),
})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"

tui_start 180 55 'skip setup|Coding ·' || e2e_done
if ! wait_for 'Coding ·' 2; then tui_keys s; fi
tui_keys BTab
expect_meta "planning mode is active" "Planning ·"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model is selected" "Planning · mock-model"
tui_keys "Draft the parser graph." Enter
expect "plan turn finishes" "Plan graph ready."
expect "in-progress state reaches the canvas" "[-] Build parser"
expect "file metadata reaches the canvas" "src/parser.rs"
expect "dependency identity reaches the canvas" "after wire"
tui_quit || e2e_done
E2E_BONSAI_ARGS=(--continue)
tui_start 180 55 'Coding ·' || e2e_done
tui_keys BTab
expect_meta "reopened session can inspect its plan" "Planning ·"
expect "in-progress state survives resume" "[-] Build parser"
expect "dependency survives resume" "after wire"
tui_quit
e2e_done
