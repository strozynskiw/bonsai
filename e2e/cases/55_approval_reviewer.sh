#!/usr/bin/env bash
# The approval reviewer allows a request once, or leaves it to the user.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "55_approval_reviewer: a second model looks at approval requests"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_approval_reviewer_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
mkdir -p "$E2E_BONSAI_HOME"
printf '[permissions]\nreviewer = "openai-compatible:mock-judge"\n' > "$E2E_BONSAI_HOME/config.toml"

tui_start 170 48 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Run the scripted probes." Enter
# The first command runs without a prompt, so the first prompt is the second.
expect "the user is asked about the second command" "Allow this command to run"
expect "the prompt names the second command" "echo REVIEW_TWO"
expect "the prompt says why" "the mock judge says ask"
tui_keys a
expect "the third command asks" "rm -rf review-three"
forbid "the reviewer has no say in a deletion" "Needs approval · approval reviewer"
tui_keys d
expect "the run ends" "REVIEW_RUN_FINISHED"

tui_keys "/permissions list" Enter
expect "the list has the reviewer's decisions" "Approval reviewer (newest first)"
expect "with the model and reason" "openai-compatible:mock-judge · the mock judge says allow"
tui_keys "/cost" Enter
expect "the cost report counts both reviews" "approval reviewer 2 calls | ↑600 ↓20"
tui_keys Escape

reviews="$(grep -c '"model":"mock-judge"' "$provider_requests")"
if [ "$reviews" -eq 2 ] && ! grep '"model":"mock-judge"' "$provider_requests" | grep -q "review-three"; then
  _pass "the deletion never reached the reviewer"
else
  _fail "expected two reviews without the deletion, got $reviews"
fi
cp "$provider_requests" "$E2E_EVIDENCE/provider-requests.jsonl"
tui_quit
e2e_done
