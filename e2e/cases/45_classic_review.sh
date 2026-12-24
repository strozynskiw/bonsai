#!/usr/bin/env bash
# A local review should never submit the preserved draft or start an agent review.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "45_classic_review: inspect, resize and return"

mkdir -p "$E2E_HOME/grove/src"
cd "$E2E_HOME/grove" || exit 1
git init -q -b fix/parser-tabs
requests="$E2E_EVIDENCE/requests.jsonl"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import json
import sys
import time
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT, singleton

ready, requests = map(Path, sys.argv[1:])
path = "src/parser.rs"
Path(path).write_text("fn clean(s: &str) -> &str {\n    s.trim_matches(' ')\n}\n")
edit = [{"name": "edit", "arguments": json.dumps({
    "path":path, "old_string":"s.trim_matches(' ')", "new_string":r"s.trim_matches([' ', '\t'])",
    "change_note":"Preserve nonbreaking spaces."
})}]
SCRIPT.clear()
SCRIPT.update({
    1: ("", singleton(path)),
    2: ("Only ASCII spaces are trimmed.", []),
    3: ("", edit),
    4: ("The tab case needs a rerun.", []),
})
# Release the edit only once Find owns focus. Keep this deterministic on
# slower hosts too, without relying on fixed UI delays.
class ReviewServer(BatchingServer):
    def record_request(self, payload):
        request_id = super().record_request(payload)
        if request_id == 3:
            for _ in range(300):
                if ready.with_suffix(".release").exists():
                    break
                time.sleep(0.05)
        return request_id

with ReviewServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$ready" ] && break
  sleep 0.05
done
[ -s "$ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$ready")"
tui_start 104 26 || e2e_done
expect "unborn branch" "fix/parser-tabs"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Read src/parser.rs" Enter
expect "read completed" "Only ASCII spaces"
tui_keys "Trim tabs too." Enter
tui_keys F7 "ASCII spaces"
expect "find during run" "Only ASCII spaces"
touch "$ready.release"
expect "permission" "workspace-write"
tui_keys F9
expect "review cannot replace approval" "workspace-write"
tui_keys a
expect "approval returns to Find" "Find · This session"
expect "search survives approval" "ASCII spaces"
expect "agent finished while searching" "completed"
expect "search update visible" "Session updated"
tui_keys C-u "tab case needs"
expect "frozen results" "No matches"
tui_keys F5
expect "refresh keeps query" "Filter  tab case needs"
expect "fresh answer" "The tab case needs a rerun."
tui_keys Escape
expect "edit applied" "tab case needs"
expect "inline reason" "Preserve nonbreaking spaces."
expect "sidebar counts accepted edit" "Changed · 1"
expect "sidebar names the review command" "/changes · Code first"
forbid "tree yields to work" "[ /bonsai ]"
before="$(wc -l < "$requests")"
tui_keys "Draft stays here" Left Left Left Left Tab Tab
tui_keys Down Down
expect "keyboard can select a sidebar file" "> src/parser.rs"
tui_keys Enter
expect "sidebar opens the recorded patch" "Code first · src/parser.rs"
tui_keys Escape
expect "returns to the same sidebar file" "> src/parser.rs"
tui_keys Escape
expect_input "sidebar kept the draft" "Draft stays here"
tui_keys F9
expect "session work" "Work · This session"
tui_keys f "pars.rs" Left Left Left
expect "file filter caret" "pars▏.rs"
tx set-buffer "er"
tx paste-buffer -p -t "$E2E_SESSION"
expect "paste before the extension" "parser▏.rs"
expect "file result" "src/parser.rs"
tui_keys Escape
expect "files return to work" "Work · This session"
tui_keys Enter
expect "local review" "Code first"
expect "saved edit note" "Preserve nonbreaking spaces."
tui_keys Down Down
tui_keys v
expect "wide comparison" "Before ·"
expect "aligned patch counts screen rows" "Row 3/4"
tui_keys Down
expect "down skips the other half of the same row" "Row 4/4"
tui_keys Up Tab
expect "switch sides on the same row" "Row 3/4"
tx resize-window -t "$E2E_SESSION" -x 80 -y 24
tx resize-pane -t "$E2E_SESSION" -x 80 -y 24
expect "reason below code" "Preserve nonbreaking spaces."
expect "right pane maps to the addition" "Line 4/5"
tui_keys Up
expect "unified view includes the removal again" "Line 3/5"
tx resize-window -t "$E2E_SESSION" -x 64 -y 16
tx resize-pane -t "$E2E_SESSION" -x 64 -y 16
expect "narrow unified hunk" "Hunk 1/1"
tui_keys w
expect "narrow reason" "Why this change?"
tui_keys q
expect "preview" "Question preview"
tui_keys i
expect "protect existing draft" "Draft protected"
tui_keys Escape
tui_keys s
expect "retained request" "Trim tabs too."
for _ in {1..4}; do tui_keys Escape; done
expect_input "four levels back to the draft" "Draft stays here"
tui_keys F7 "ASCII spaces"
expect "find in retained transcript" "Only ASCII spaces"
tui_keys Enter
expect "inspect result" "Source · Bonsai"
tui_keys Escape
tui_keys Escape
expect_input "find preserved the draft" "Draft stays here"
tui_keys "right "
expect_input "exact cursor restored" "Draft stays right here"
tui_keys F7 "trim_matchs" Left
expect "caret moves with no matches" "trim_match▏s"
tui_keys "e" Right
expect "find in patch" "trim_matches▏"
tui_keys End Left F5
expect "refresh keeps selection and caret" "4/4   Filter  trim_matche▏s"
tui_keys Right Enter
expect "open last match in edit output" "Source · edit"
expect "navigation hint" "n next  N prev"
tui_keys N
expect "move from output to patch" "Code first"
expect "jump to the added line" "Line 4/5"
tui_keys N
expect "previous match is the removed line" "Line 3/5"
tui_keys n
expect "next match is the added line" "Line 4/5"
tui_keys N
expect "jump back without reopening Find" "Line 3/5"
tui_keys Escape
expect "return to selected result" "2/4   Filter  trim_matches"
tui_keys Escape
expect_input "navigation preserved the draft" "Draft stays right here"
tui_keys End C-u
tui_keys "/work" Enter
expect "work command is local" "Work · This session"
tui_keys Escape
tui_keys "/find" Enter
expect "find command is local" "Find · This session"
tx set-buffer "ASCII spaces"
tx paste-buffer -p -t "$E2E_SESSION"
expect "paste filters the foreground list" "Only ASCII spaces"
tui_keys Escape
forbid_input "filter paste stays out of the composer" "ASCII spaces"
tui_keys "/changes" Enter
expect "changes is local" "Code first"
expect "reopen same line" "Line 3/5"
tui_keys Enter
expect "enter asks about the selected line" "Ask Bonsai"
tui_keys "Why not use trim()?" Tab
expect "tab switches to a fix" "Request a fix"
expect "switching preserves the comment" "Why not use trim()?"
tui_keys Left
tui_keys Escape
expect "back returns to the selected line" "Line 3/5"
expect "unfinished comment stays on this line" "Enter resume Fix"
tui_keys f
expect "file list marks the revision with the comment" "Draft  src/parser.rs"
tui_keys Escape
tui_keys Home
expect "a jump is available away from the draft" "d next draft"
tui_keys d
expect "jump to the saved comment" "Enter resume Fix"
tui_keys w
expect "consult the reason" "Why"
tui_keys Escape
tui_keys Enter
expect "return to the same intent" "Request a fix"
tui_keys " here"
expect "typing continues at the saved caret" "Why not use trim() here▏?"
tui_keys C-u Escape
forbid "cleared comment is gone" "Enter resume Fix"
tui_keys w q
expect "prepare a question with an empty composer" "i insert draft"
tx resize-window -t "$E2E_SESSION" -x 40 -y 10
tx resize-pane -t "$E2E_SESSION" -x 40 -y 10
expect "insert visible" "i insert draft"
tx resize-window -t "$E2E_SESSION" -x 32 -y 9
tx resize-pane -t "$E2E_SESSION" -x 32 -y 9
expect "obscured" "Resize to 40"
tui_keys i
tx resize-window -t "$E2E_SESSION" -x 80 -y 24
tx resize-pane -t "$E2E_SESSION" -x 80 -y 24
expect "not inserted offscreen" "Question preview"
tui_keys i
forbid "explicit insert closes" "Question preview"
tui_keys C-Home
expect "unsent draft" "Explain this recorded change"
tui_keys Escape
if [ "$before" = "$(wc -l < "$requests")" ]; then
  _pass "inspection issued no provider requests"
else
  _fail "unexpected provider request"
fi
tui_quit
e2e_done
