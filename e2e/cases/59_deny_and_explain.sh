#!/usr/bin/env bash
# A refusal can say what to do instead, and a question takes a typed answer.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "59_deny_and_explain: feedback and typed answers in one turn"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_deny_and_explain_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
project="$E2E_HOME/project"
mkdir -p "$project"
cd "$project" || { _fail "project folder"; e2e_done; }
tui_start 120 40 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Write the file and name the release." Enter
expect "first write asks" "first.txt"
expect "the footer offers a reason beside deny" "E say why"
expect "each lasting choice says what it does" "S allow for this session"
expect "a saved refusal names the project" "N always deny in this project"
expect "the scope stands beside the choices" "S, P and N cover only these files"

tui_keys e
expect "E opens one line" "Deny and explain"
tui_keys "yes a p"
tui_keys Escape
expect "Esc returns to the same request" "E say why"
tui_keys e
tui_keys "Use second.txt" Enter
expect "the same turn continues with the user's words" "second.txt"
expect "the next action still asks" "E say why"
if [ ! -e first.txt ] && [ ! -e second.txt ]; then
  _pass "the reason approved nothing"
else
  _fail "an explained refusal wrote a file"
fi
tui_keys a

expect "the question offers another answer" "F2 Other"
if [ -e second.txt ] && [ ! -e first.txt ]; then
  _pass "only the approved file was written"
else
  _fail "unexpected files after the second request"
fi
tui_keys F2
tui_keys "Birch" Enter
expect "the agent received the typed answer" "DENY_EXPLAIN_OK"
forbid "no answer went missing" "DENY_EXPLAIN_BROKEN"
forbid "a refusal is not counted as a failure" "0 ok / 1 failed"
cp "$provider_requests" "$E2E_EVIDENCE/provider-requests.jsonl"
expect_meta "the turn returns to idle" "● Coding · mock-model"
tui_quit
e2e_done
