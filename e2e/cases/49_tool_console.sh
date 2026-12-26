#!/usr/bin/env bash
# Follow a real foreground process through a scripted local provider.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "49_tool_console: stream and inspect Bash output"

mkdir -p "$E2E_HOME/grove/src"
cd "$E2E_HOME/grove" || exit 1
git init -q -b test/console
requests="$E2E_EVIDENCE/requests.jsonl"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import json
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
def run(cmd):
    return [{"name":"bash","arguments":json.dumps({"command":cmd})}]
Path("check.sh").write_text("""i=1
while [ $i -le 80 ]; do
  echo "test parser::case_$i ... ok    verifies that the original indentation survives a round trip"
  i=$((i + 1))
done
echo 'Checking workspace dependencies'
echo 'Compiling grove v0.2.1'
printf 'name\\tage\\tscope\\nSam\\t25\\tlocal\\n'
echo 'test cli::preserves_tabs ... ok'
echo 'test cli::keeps_comments ... ok'
echo 'Waiting for smoke tests'
while [ ! -f more ]; do sleep 0.1; done
sleep 0.3
echo 'test cli::smoke ... ok'
while [ ! -f finish ]; do sleep 0.1; done
echo 'All checks finished'
""")
SCRIPT.clear()
Path("format.sh").write_text("echo 'Formatting verified'\n")
SCRIPT.update({1:("",run("sh check.sh")),2:("",run("sh format.sh")),3:("Checks complete.",[])})
with BatchingServer(("127.0.0.1", 0), requests) as server:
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
resize_terminal() {
  local before
  before="$(semantic_tui_text | cksum)"
  tx resize-window -t "$E2E_SESSION" -x "$1" -y "$2"
  tx resize-pane -t "$E2E_SESSION" -x "$1" -y "$2"
  wait_for_screen_settle "$before"
}
tui_start 120 32 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "/autonomy ask" Enter
tui_keys "Run project checks" Enter
expect "approval before execution" "╭Permission"
tui_keys a
expect "live output" "Waiting for smoke tests"
expect "live output has a chat rail" "┃   Waiting for smoke tests"
expect "multiple lines" "test cli::preserves_tabs"
expect "chat aligns tabbed output" "Sam     25      local"
forbid "bounded tail" "case_80"
tui_keys "My draft"

# Click a streamed row, rather than the header. Coordinates are one-based.
row="$(tui_text | awk '/Waiting for smoke tests/ {print NR; exit}')"
if [ -z "$row" ]; then
  _fail "missing live output row"
  touch more finish
  e2e_done
fi
tx send-keys -t "$E2E_SESSION" -l $'\033[<0;10;'"$row"$'M\033[<0;10;'"$row"'m'
expect "opens on output" "1 Results"
expect "output sits inside the terminal frame" "╭ Terminal "
expect "follows latest output" "test parser::case_80"
expect "console aligns tabbed header" "name    age     scope"
expect "console aligns tabbed values" "Sam     25      local"
forbid "initial rows scrolled off" "case_1 ..."
tui_keys Home
expect "follow paused" "paused"
expect "first line" "case_1 ..."
# One row per test at full width, two or three on smaller terminals.
tx send-keys -t "$E2E_SESSION" -N 34 Down
expect "paused on a middle test" "case_35 ..."
# case_35 enters at the bottom; the last key makes it the top row.
expect_gone "every key arrived" "case_34 ..."
for dimensions in "76 19" "40 10" "120 32"; do
  read -r width height <<< "$dimensions"
  resize_terminal "$width" "$height"
  expect "reading position at $dimensions" "case_35 ..."
  forbid "no doubled chat frame at $dimensions" "╭╭Tool"
  forbid "the draft stays covered at $dimensions" "My draft"
done
# Search this tab without leaving the running call or sending a draft.
tui_keys F7 "case_65"
expect "find in live results" "parser::case_65"
expect "one matching result" "1/1"
tui_keys C-u "CASE_7" Up
expect "previous wraps to last occurrence" "11/11"
resize_terminal 40 10
expect "find survives wrapping" "parser::case_79"
tui_keys Enter
expect "next wraps to first occurrence" "parser::case_7 ..."
resize_terminal 120 32
tui_keys C-u "case_35"
tui_keys Escape
expect "Esc leaves the current result visible" "parser::case_35"
# Restore the top row for the per-tab position checks below.
tui_keys Home
tx send-keys -t "$E2E_SESSION" -N 34 Down
expect "return to paused line" "case_35 ..."
expect_gone "every key arrived again" "case_34 ..."
tui_keys Right
expect "Right opens Command" "▎ command"
expect "command tab" "sh check.sh"
tui_keys /
tx send-keys -t "$E2E_SESSION" -l $'\033[200~check.sh\n/exit\033[201~'
expect "paste stays in command search" "Find check.sh"
expect "command match" "1/1"
forbid "command tab keeps its full width" "╭ Terminal "
tui_keys Tab
expect "access tab" "authorization"
forbid "changing tabs ends search" "Find check.sh"
tui_keys 4
expect "retained output" "[authorization]"
tui_keys End
expect "end of raw output" "Waiting for smoke tests"
tui_keys 1
expect "pause survives tab switch" "paused"
expect "results restored" "case_35 ..."
tui_keys Left
expect "Left wraps to Raw" "Waiting for smoke tests"
forbid "Raw is outside the terminal frame" "╭ Terminal "
# Click the visible Command tab and resize before returning to Results.
tx send-keys -t "$E2E_SESSION" -l $'\033[<0;18;4M\033[<0;18;4m'
expect "click Command" "▎ command"
resize_terminal 76 19
tui_keys 1
expect "return after resizing on another tab" "case_35 ..."
touch more
tui_keys End
expect "follows new lines" "test cli::smoke ... ok"
tui_keys 4
tui_keys 1
expect "resume on results" "test cli::smoke ... ok"
expect "live follow restored" "live  $ sh check.sh"
resize_terminal 120 32
tui_keys 2
expect "inspect command while running" "▎ command"
tui_keys F7 "check.sh"
touch finish
expect "next command needs approval" "╭Permission"
expect "second command is shown" "sh format.sh"
forbid "reader is suspended during approval" "Find check.sh"
resize_terminal 76 19
tui_keys a
expect "approval returns to the command search" "Find check.sh"
expect "finished while inspecting command" "done"
tui_keys Escape
resize_terminal 120 32
tui_keys 1
expect "following includes final output" "All checks finished"
tui_keys Escape
expect_input "draft intact" "My draft"
expect "completed" "Checks complete."
forbid "successful command collapses" "Waiting for smoke tests"
tui_keys F9
# The files the script waited for are listed before the calls.
tui_keys Down Down
expect "Work preview" "Selected call"
# The formatting check is now the most recent call.
tui_keys End Enter
expect "open retained results" "1 Results"
# This output is longer than the chat preview, but fits the command capture.
tui_keys End
expect "retained output extends past the preview" "All checks finished"
resize_terminal 76 19
expect "end stays visible on resize" "All checks finished"
resize_terminal 120 32
# The command summary also repeats the last few lines. Check a middle
# case beyond the preview so that footer alone cannot satisfy this test.
tui_keys 4 Home
tx send-keys -t "$E2E_SESSION" -N 54 Down
expect "raw includes the retained middle" "parser::case_66"
tui_keys 1
expect "completed Results keeps its place" "All checks finished"
tui_keys 4
expect "Raw keeps its own place" "parser::case_66"
tui_keys Escape
expect "return to Work" "Work · This session"
tui_keys Escape
expect_input "draft survives review" "My draft"
tui_keys F7 "case_78"
expect "find beyond chat preview" "parser::case_78"
tui_keys Escape
expect_input "draft survives search" "My draft"
e2e_done
