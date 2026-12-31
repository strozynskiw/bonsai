#!/usr/bin/env bash
# Answering one question leaves the other open, and each row shows its outcome.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "60_deferred_questions: indicators follow each question at 80 columns"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_deferred_questions_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
project="$E2E_HOME/project"
mkdir -p "$project"
echo "release notes" > "$project/notes.txt"
cd "$project" || { _fail "project folder"; e2e_done; }
tui_start 80 40 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "Prepare the release report." Enter

expect "the first question opens" "Table"
tui_keys Tab
expect "the second question opens" "Oak"
tui_keys Tab
expect "hidden questions leave a readable command" "/questions"
tui_keys "/questions" Enter
expect "the first question returns" "Table"
tui_keys Down Enter
expect "its row shows the outcome" "→ answered"
expect "a short notice keeps the command" "Waiting for your answers. · /questions"
expect "the other question keeps the indicator" "Waiting for you · /questions"
expect "the other row stays open" "→ asked separately"
tui_keys "/questions" Enter
expect "the second question returns" "Oak"
tui_keys Down Enter
expect "both answers arrive" "BOTH_ANSWERS_OK"
expect_gone "nothing waits any more" "Waiting for you"
settled() {
  forbid "no row is left open: $1" "asked separately"
  forbid "no row is unanswered: $1" "not answered"
  if [ "$(tui_text | grep -c '→ answered')" -eq 2 ]; then
    _pass "both rows are answered: $1"
  else
    _fail "expected two answered rows: $1"
  fi
}
settled "live"
tui_quit

E2E_BONSAI_ARGS=(-c)
tui_start 80 40 || e2e_done
expect "the chat is restored" "BOTH_ANSWERS_OK"
settled "resumed"
forbid "nothing waits after a restart" "Waiting for you"
tui_quit
e2e_done
