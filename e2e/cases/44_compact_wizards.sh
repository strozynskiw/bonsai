#!/usr/bin/env bash
# The final fields of a form and the end of a review must be reachable at 64x16.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "$0")/.." && pwd)/lib.sh"
e2e_begin "44_compact_wizards: edit, inspect the tail, back, cancel and save"

mkdir -p "$E2E_HOME/project"
cd "$E2E_HOME/project" || exit 1
tui_start 64 16 || e2e_done

tui_keys "/agents" Enter
expect "agent list opens" "Agents & Subagents"
tui_keys a
expect "agent details open" "1/4"
tui_keys "parser-review" Down "Check whitespace cases" Tab
expect "advance to tools" "2/4"
tui_keys PageDown
expect "paged selection remains visible" "> ["
tui_keys Tab "Review the parser before editing." Tab
expect "agent review opens" "4/4"
tui_keys PageDown PageDown
expect "review reaches the end of the prompt" "Review the parser before editing."
expect "review can be cancelled" "Esc cancel"
tui_keys BTab
expect "back restores prompt editor" "3/4"
expect "back preserves the prompt" "Review the parser before editing."
tui_keys Escape
tui_keys Escape
expect_meta "cancel returns to the composer" "Coding ·"

tui_keys "/memory" Enter
expect "memory list opens" "Memory"
tui_keys a
expect "memory details open" "1/3"
tui_keys Down Down Down "Parser reminder" Tab
expect "memory editor opens" "2/3"
lines=()
for n in {1..15}; do lines+=("Case $n" Enter); done
tui_keys "${lines[@]}" "Final line"
expect "editor follows the caret" "Final line"
tui_keys Tab
expect "review shows the destination" "parser-reminder.md"
tui_keys PageDown PageDown PageDown
expect "review reaches the last line" "Final line"
expect "review keeps the save action visible" "Enter save"
tui_keys BTab
expect "back restores the body" "Final line"
tui_keys Tab
expect "review starts at the top again" "3/3"
tui_keys Enter
expect "save returns to the list" "╭Entry"
expect "created memory is selected in the list" "parser-reminder"
forbid "review is closed" "Enter save"
tui_keys Escape
tui_quit
e2e_done
