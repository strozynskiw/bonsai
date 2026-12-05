#!/usr/bin/env bash
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "25_composer_emacs_keys: input movement and deletion"
tui_start 120 35 || e2e_done
tui_keys "abcde" C-b C-b C-d C-b "X" C-e "Z" C-b C-f "Q"
expect "control shortcuts edit at the intended cursor positions" "abXceZQ"
tui_keys C-a C-d
forbid "Ctrl+A still selects all and Ctrl+D deletes the selection" "abXceZQ"

tui_keys "alpha" M-Enter "beta" Up Home C-f C-e "Z"
expect "Ctrl+E stops at the current line rather than the end of the draft" "alphaZ"
expect "editing the first line preserves the second line" "beta"
tui_keys C-a C-d

tui_keys "a界é" C-b C-d
expect_input "Ctrl+B and Ctrl+D handle accented characters" "a界"
forbid_input "forward delete removes the accented character" "é"
tui_keys C-b C-d
expect_input "forward delete preserves the preceding character" "a"
forbid_input "forward delete removes a wide character as one character" "界"
tui_keys Home C-d C-d
expect_input "deleting the last character restores the empty-draft hint" "Ask the agent to"
if tui_alive; then
  _pass "Ctrl+D on an empty draft does not exit the TUI"
else
  _fail "Ctrl+D on an empty draft exited the TUI"
fi

tui_keys "/keys" Enter
expect "key guide lists composer movement" "Ctrl+B / Ctrl+F"
expect "key guide lists line-end movement" "Ctrl+E"
expect "key guide lists forward delete" "Ctrl+D"
expect "key guide keeps Ctrl+A as select-all" "select all"
tui_keys Escape
tui_quit
e2e_done
