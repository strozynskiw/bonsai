#!/usr/bin/env bash
# A permission prompt that arrives mid-sentence must not read the next letters
# as its answer.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "54_prompt_while_typing: typing never answers a permission prompt"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_late_permission_provider.py" "$provider_ready" "$provider_requests" "$E2E_HOME/TYPING_MARKER" &
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
tui_start 170 48 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Run the scripted permission probes." Enter

# Type through the moment the prompt arrives, about two seconds in.
message="also pass as a snack and pass as a snack and pass as"
for ((index = 0; index < ${#message}; index++)); do
  tx send-keys -t "$E2E_SESSION" -l -- "${message:index:1}"
  sleep 0.08
done
expect "the prompt opens once typing pauses" "Allow this command to run"
if [ "$(wc -l < "$provider_requests")" -eq 1 ]; then
  _pass "no letter answered the prompt"
else
  _fail "typing answered the prompt"
fi
tui_keys d
expect "a deliberate answer still works" "TYPING_MARKER"
tui_keys d
expect "the denial reaches the model" "COMPOUND_ALLOW_DENIED"
expect_input "the draft survives the prompts" "pass as"
tui_keys C-u
tui_quit
e2e_done
