#!/usr/bin/env bash
# Verify ordering and literal shell text on the linear terminal surface.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "43_accessibility: linear transcript and literal text"
provider_ready="$E2E_HOME/provider-url"
python3 "$E2E_LIB_DIR/mock_completion_provider.py" "$provider_ready" "$E2E_HOME/requests.jsonl" &
E2E_HELPER_PID=$!
for _ in {1..80}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "mock provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
E2E_BONSAI_ARGS=(--screen-reader --reduced-motion)
tui_start 220 65 "Welcome to Bonsai" keep || e2e_done
expect "setup has a heading" "Choose what this project may do"
forbid "setup has no decorative blocks" "▀"
forbid "setup has no decorative lower blocks" "▄"
tui_keys Escape
expect_meta "setup closes" "Coding ·"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "local model is active" "Coding · mock-model"
literal='cargo test --locked -- "żółć" ...'
tui_keys "$literal" Enter
expect "answer received" "deterministic request-1 complete."
if tui_text | python3 -c '
import sys
pane = sys.stdin.read()
start = pane.index("You:")
command = pane.index(sys.argv[1], start)
reply = pane.index("Bonsai:", command)
pane.index("deterministic request-1 complete.", reply)
' "$literal"; then _pass "author, unchanged command, and answer occur in order"
else _fail "author labels or literal command lost"; fi
tui_quit
e2e_done
