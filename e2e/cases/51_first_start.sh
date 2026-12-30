#!/usr/bin/env bash
# First start: connect later, then send the task that waited for a provider.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "51_first_start: a task waits until a provider is connected"
mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
provider_ready="$E2E_HOME/provider-url"
requests="$E2E_EVIDENCE/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_completion_provider.py" "$provider_ready" "$requests" &
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "mock provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"

E2E_NO_PROVIDER=1
tui_start 120 34 "Welcome to Bonsai" keep || e2e_done
expect "setup starts with a provider" "> Connect"
tui_keys Enter
expect "connect opens the provider list" "Authorize Provider"
tui_keys Escape
expect "closing the list returns to setup" "> Connect"
tui_keys End Enter
expect_meta "a provider can wait" "Coding ·"
tui_keys "First task" Enter
expect "the provider list opens" "Authorize Provider"
tui_keys Escape
expect "the task asks for a provider" "Connect a provider. Your task is sent right after."
expect_input "the task stays in the composer" "First task"
tui_keys C-u
tui_quit || e2e_done

# One provider is connected now, so its model is used without asking.
E2E_NO_PROVIDER=
tui_start 120 34 "Welcome to Bonsai" keep || e2e_done
expect "a connected provider leaves one screen" "Choose what this project may do"
tui_keys End Enter
expect "limits can change during setup" "Autonomy"
tui_keys Escape
expect "closing them returns to setup" "> Sandbox and autonomy"
tui_keys "Second task" Enter
expect "a message typed too early is kept" "Your message is kept"
expect "its Enter chooses nothing" "Choose what this project may do"
tui_keys Home Down Enter
expect_meta "setup closes" "Coding ·"
expect_input "the message is ready to send" "Second task"
tui_keys Enter
expect "the held task is sent" "deterministic request-1 complete."
expect_meta "the connected model is in use" "Coding · mock-model"
if [ "$(wc -l < "$requests")" -eq 1 ] && grep -q "Second task" "$requests"; then
  _pass "the task is sent once"
else
  _fail "unexpected provider requests"
fi
tui_quit || e2e_done
tui_start 120 34 '(Coding|Planning) ·' keep || e2e_done
forbid "finished setup stays closed" "Welcome to Bonsai"
tui_quit || e2e_done

# A quoted task is model input even when it resembles a shell shortcut.
# The resumed chat must be installed before the new message is submitted.
E2E_BONSAI_ARGS=(-c --isolation off "!echo follow up")
tui_start 120 34 '(Coding|Planning) ·' keep || e2e_done
expect "the command-line prompt runs without another Enter" "deterministic request-2 complete."
if [ "$(wc -l < "$requests")" -eq 2 ] &&
  tail -1 "$requests" | grep -q "Second task" &&
  tail -1 "$requests" | grep -q "!echo follow up"; then
  _pass "the prompt is sent once with the resumed conversation"
else
  _fail "missing history or unexpected prompt routing"
fi
tui_quit
e2e_done
