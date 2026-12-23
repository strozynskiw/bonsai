#!/usr/bin/env bash
# Check the real picker, input routing and provider request count.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "42_recovery_and_help: explicit retry and safe command insertion"
provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_completion_provider.py" "$provider_ready" "$provider_requests" --reject-first &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "mock provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
tui_start 180 55 "Welcome to Bonsai" keep || e2e_done
tui_keys Enter Enter
expect "connect opens the real provider list" "Authorize Provider"
tui_keys Escape
expect "return to the original wizard step" "> Connect"
tui_keys Down Enter
expect "existing providers lead to model selection" "Filter models:"
tui_keys Escape
expect "original choice is still selected" "> Use connected model"
tui_keys End Enter End Enter
expect "skipping either choice requires no sign-in" "Choose workspace trust"
tui_keys Escape
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys BTab
expect_meta "planning mode is active" "Planning ·"
tui_keys "/model" Enter
expect "planning offers explicit reuse" "F6 use Coding model"
tui_keys F6
expect_meta "planning picked the Coding model" "Planning · mock-model"
tui_keys BTab
expect_meta "Coding still uses the original model" "Coding · mock-model"
tui_keys "/help" Enter
expect "command board opens" "Slash commands"
tui_keys "/modls" Left Left
expect "help caret moves between letters" "/mod▏ls"
tx set-buffer $'e\n/quit'
tx paste-buffer -pr -t "$E2E_SESSION"
expect "help accepts one pasted line at the caret" "/mode▏ls"
expect "alias selects the canonical command" "> /model "
tui_keys Enter
expect_input "Enter inserts without execution" "/model"
forbid "picker does not open implicitly" "Filter models:"
tui_keys C-u Escape
tui_keys "/help" Enter
expect "command board opens again" "Slash commands"
tui_keys "/discard" Enter
expect_input "destructive command stays in composer" "/discard"
tui_keys C-u Escape
tui_keys "Fix this request "
tx set-buffer $'discarded-paste-a\ndiscarded-paste-b\ndiscarded-paste-c\ndiscarded-paste-d'
tx paste-buffer -pr -t "$E2E_SESSION"
expect_input "rejected request includes a folded paste" "4 lines"
tui_keys Enter
expect "provider error is retained" "fixture rejected parameter"
expect_meta "prompt recovery offered" "F4 edit"
tui_keys F5
expect "model switch action opens picker" "Filter models:"
tui_keys Escape
tui_keys F4
expect_input "rejected request is editable" "Fix this request"
expect_input "editing keeps the original paste" "4 lines"
tui_keys Escape
forbid_input "clear the editable retry before recalling history" "4 lines"
tui_keys Up
expect_input "history also keeps the folded paste" "4 lines"
tui_keys F2
expect "history preview includes the last line" "discarded-paste-d"
tui_keys Escape
if [ "$(wc -l < "$provider_requests")" -eq 1 ]; then _pass "no automatic retry"
else _fail "unexpected provider call"; fi
tui_keys C-u "Replacement only" Enter
expect "explicit retry succeeds" "deterministic request-2 complete."
expect_meta "explicit retry has settled" "● Coding"
expect "only the accepted prompt seeds the title" "Chat · Replacement only"
tui_keys "/ctx" Enter
expect "context identifies its largest role" "Largest share"
tui_keys Escape
tui_keys "/perf" Enter
expect "performance identifies the longest stage" "longest stage"
tui_keys Escape
tui_keys "/episodes" Enter
expect "episodes summarize eviction" "tokens evicted"
tui_keys Escape
tui_keys "/usage" Enter
expect "unpriced model is not reported as free" "unpriced session"
tui_keys Escape
tui_quit || e2e_done
E2E_BONSAI_ARGS=(-c)
tui_start 180 55 || e2e_done
expect "accepted title survives restart" "Chat · Replacement only"
tui_keys "Continue this conversation" Enter
expect "resumed request succeeds" "deterministic request-3 complete."
expect_meta "resumed turn has settled" "● Coding"
tui_quit || e2e_done
if python3 - "$provider_requests" <<'PYTEST'
import json, sys
with open(sys.argv[1], encoding="utf-8") as stream:
    requests = [json.loads(line)["messages"] for line in stream]
assert len(requests) == 3
assert "discarded-paste-d" in json.dumps(requests[0])
# A named memory note may follow the human turn on the wire.
def human_prompts(messages):
    return [m["content"] for m in messages if m["role"] == "user" and not m.get("name")]

assert human_prompts(requests[1]) == ["Replacement only"]
assert human_prompts(requests[2]) == ["Replacement only", "Continue this conversation"]
for messages in requests[1:]:
    history = json.dumps(messages)
    assert "Fix this request" not in history
    assert "discarded-paste-" not in history
PYTEST
then _pass "retry and resume keep only the corrected request"
else _fail "unexpected retry or resume history"; fi
e2e_done
