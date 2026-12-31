#!/usr/bin/env bash
# Replay the small-terminal, reflow and edit-reporting failures against the real TUI.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "40_tui_regressions: visibility, transcript reflow and tool output"

mkdir -p "$E2E_HOME/project/src" "$E2E_HOME/project/.git/hooks"
cd "$E2E_HOME/project" || exit 1
touch .git/hooks/sendemail-validate.sample
provider_ready="$E2E_HOME/provider-url"
requests="$E2E_EVIDENCE/provider-requests.jsonl"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$provider_ready" "$requests" <<'PY' &
import json
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT, singleton

ready, requests = map(Path, sys.argv[1:])
path = "src/numbers.txt"
Path(path).write_text("".join(f"{i:02} | " + "0123456789" * 12 + "\n" for i in range(1, 15)))
cases = "\n\n".join(f"**Case {i:03}** — Verify that a padded value is accepted and invalid input returns None." for i in range(1, 151))
edit = [{"name": "edit", "arguments": json.dumps({"path": path, "old_string": "01 |", "new_string": "AA |"})}]
SCRIPT.clear()
SCRIPT.update({
    1: (cases, []),
    2: ("", singleton(path)),
    3: ("Read finished.", []),
    4: ("", edit),
    5: ("Decision received.", []),
    6: ("", edit),
    7: ("Second decision received.", []),
})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..80}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
cp src/numbers.txt "$E2E_HOME/original"

resize_terminal() {
  local before
  before="$(semantic_tui_text | cksum)"
  tx resize-window -t "$E2E_SESSION" -x "$1" -y "$2"
  tx resize-pane -t "$E2E_SESSION" -x "$1" -y "$2"
  wait_for_screen_settle "$before"
  evidence_screen
}

tui_start 50 12 'Welcome to Bonsai' keep || e2e_done
expect "default choice is visible" "> Trust this workspace"
tui_keys End
expect "moving the selection reveals the choice" "> Sandbox and autonomy"
resize_terminal 80 15
expect "short setup keeps the final choice visible" "> Sandbox and autonomy"
expect "short setup keeps Enter reachable" "Enter continue"
expect "short setup keeps arrow navigation reachable" "Up/Down move"
# The full network explanation takes priority over decorative tree columns.
# When there is room for the tree, its caption must still clear the hints.
if semantic_tui_text | grep -q "let roots take hold"; then
  expect "short tree caption remains complete" "let roots take hold"
fi
resize_terminal 103 26
if wait_for "let roots take hold" 2 && wait_for "Enter continue +Up/Down move" 2; then
  _pass "tree caption stays clear of key hints"
else
  _fail "tree caption collides with key hints"
fi
tui_keys Home
expect "first choice visible" "> Trust this workspace"
resize_terminal 12 8
tui_keys Down Enter
resize_terminal 103 26
expect "tiny terminal cannot move or confirm an invisible choice" "> Trust this workspace"
tui_keys Down Enter
expect_meta "setup completed" "Coding ·"
tui_keys "/autonomy ask" Enter
expect_meta "every edit needs approval" "· ask"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "local model selected" "Coding · mock-model"

resize_terminal 64 16
tui_keys "/model" Enter
expect "compact picker opens on one model pane" "2/4"
tui_keys Left
expect "provider pane is active" "1/4"
tui_keys Right Right
expect "reasoning pane is active" "3/4"
tui_keys Right
expect "context size pane is active" "4/4"
expect "context size choices are available" "Context size"
tui_keys Left Left "zzzzzz"
expect "filter can reach zero results" "No matching models"
for width in 40 120 64; do
  resize_terminal "$width" 16
  expect "filter survives resize to $width" "Filter models: zzzzzz"
done
tui_keys Escape
expect_meta "cancelling preserves the active model" "Coding · mock-model"

tui_keys "/keys" Enter
expect "shortcut reference opened" "Shortcuts"
tui_keys End
expect "End reaches the last shortcut" "jump to the latest message"
tui_keys Up
forbid "one Up scrolls back from End" "jump to the latest message"
tui_keys Escape

resize_terminal 80 10
tui_keys "visible draft"
expect_input "draft visible at ten rows" "visible draft"
resize_terminal 80 9
forbid "no composer at nine rows" "visible draft"
tx set-buffer "pasted"
tx paste-buffer -p -t "$E2E_SESSION"
tui_keys M-m "hidden" Enter
resize_terminal 80 10
expect_input "original draft survives" "visible draft"
forbid_input "hidden keys ignored" "hidden"
forbid_input "hidden paste ignored" "pasted"
forbid_meta "hidden shortcut cannot change autonomy" "conservative"
if [ -s "$requests" ]; then
  _fail "invisible prompt sent"
  e2e_done
fi
_pass "no hidden submission"

resize_terminal 103 26
tui_keys C-u "Compare @s"
expect "file completion includes visible source" "src/"
forbid "Git internals are excluded" ".git/"
tui_keys Tab
expect_input "Tab selects the usable directory" "Compare @src/"
tui_keys Escape
tui_keys C-u "List the cases." Enter
expect "long answer finished" "Case 150"
tui_keys Tab PageUp PageUp PageUp PageUp
first_case() { tui_text | grep -oE 'Case [0-9]{3}' | head -1; }
top="$(first_case)"
[[ -n "$top" && "$top" != "Case 150" ]] || { _fail "could not scroll into the reply"; e2e_done; }
for width in 104 103 80 120 103; do
  resize_terminal "$width" 26
  if [[ "$(first_case)" == "$top" ]]; then _pass "$top stays at the top at $width columns"
  else _fail "lost $top at $width columns, now $(first_case)"; fi
done
tui_keys C-End Tab
expect "jump to latest still works" "Case 150"
resize_terminal 104 26
# Page past the first-run completion notice to measure only numbered rows.
tui_keys Tab PageUp
if [[ "$(tui_text | grep -c 'Case [0-9]')" -ge 9 ]]; then
  _pass "empty sidebar gives the transcript room for nine cases"
else
  _fail "empty sidebar consumed transcript space"
fi
tui_keys C-End Tab
resize_terminal 80 24
tui_keys "Read src/numbers.txt" Enter
expect "read tool finishes" "Read finished."
# A single read opens directly. A second Enter would close its details.
tui_keys Tab Up Up Enter
expect "opened tool output" "01 | 0123456789"
if tui_text | python3 -c '
import re, sys
body = sys.stdin.read().split("01 | ", 1)[-1].split("2: 02 | ", 1)[0]
assert re.sub(r"\D", "", body) == "0123456789" * 12, body
'; then _pass "wrapped digits are intact beside the scrollbar"
else _fail "scrollbar damaged the output"; fi
tui_keys Escape
tui_keys Tab
tui_keys "Edit the first line of src/numbers.txt" Enter
expect "edit requires permission" "workspace-write"
forbid "a pending edit is not a change" "edited src/numbers.txt"
forbid "permission owns Enter" "Enter queue"
tui_keys C-a C-p C-n M-s
expect "modified approval keys leave the request pending" "workspace-write"
if cmp -s "$E2E_HOME/original" src/numbers.txt; then
  _pass "modified keys did not authorize a write"
else
  _fail "modified keys authorized a write"
fi
tui_keys p
expect "permanent allow needs confirmation" "Y save project allow rule"
resize_terminal 40 8
expect "a hidden project decision is paused" "Esc back"
tui_keys y
resize_terminal 80 24
expect "hidden Y did not grant project access" "Y save project allow rule"
tui_keys Enter C-y
expect "Enter and Ctrl+Y cannot save a project rule" "Y save project allow rule"
# Separate events: ESC immediately followed by n encodes Alt+n on a PTY.
tui_keys Escape
forbid "back clears the allow confirmation" "Y save project allow rule"
tui_keys n
expect "permanent deny needs confirmation" "Y save project deny rule"
tui_keys Escape
tx set-buffer "obscured"
tx paste-buffer -p -t "$E2E_SESSION"
tui_keys d
expect "denial processed" "Decision received."
expect "denied call counted on its own" "Denied · 1 tool"
expect "the tool row records the refusal" "· denied"
forbid "denied edit is not a change" "edited src/numbers.txt"
forbid_input "paste behind the permission dialog ignored" "obscured"
if cmp -s "$E2E_HOME/original" src/numbers.txt; then
  _pass "denial leaves bytes unchanged"
else
  _fail "file changed after denial"
fi
tui_keys "Try the edit again." Enter
expect "retry requests permission" "workspace-write"
tui_keys p y
expect "confirmed project rule authorizes the retry" "Second decision received."
expect "completed edit is reported" "edited src/numbers.txt"
if grep -q '^AA |' src/numbers.txt; then
  _pass "approved edit changed the file"
else
  _fail "approved edit was not applied"
fi
tui_quit
e2e_done
