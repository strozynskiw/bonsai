#!/usr/bin/env bash
# Commands with nothing to do stay out of the chat, and ask for what they need.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "62_quiet_commands: notices leave the welcome screen alone at 80 columns"

tui_start 80 24 || e2e_done
welcome="$(tui_text | sed -n 3,12p)"
unchanged() {
  if [ "$(tui_text | sed -n 3,12p)" = "$welcome" ]; then _pass "$1"; else _fail "$1"; fi
}

tui_keys "/rewind" Enter
expect "/rewind says why nothing opens" "No turn checkpoints are available"
unchanged "/rewind keeps the welcome screen"
tui_keys "/resume" Enter
expect "/resume says there is nothing to resume" "No prior sessions for this project"
unchanged "/resume keeps the welcome screen"

tui_keys "/bug" Enter
expect "/bug asks for a description" "Describe the problem"
expect_input "/bug waits in the input" "/bug"
unchanged "/bug keeps the welcome screen"
tui_keys C-u
tui_keys "/export" Enter
expect "/export explains itself" "Press Enter to export this chat"
expect_input "/export offers the chat" "/export session"
forbid "no error card" "command error"
tui_keys C-u

tui_keys "/autonomy" Enter
expect "/autonomy opens in full" "Autonomy is "
expect "its last part is readable" "A allows once."
tui_keys Escape
expect_gone "Esc closes it" "Autonomy is "
unchanged "/autonomy keeps the welcome screen"

tui_keys "/review" Enter
expect "/review asks once" "Which changes should the review cover?"
forbid "/review does not repeat itself" "Choose which changes to review."
e2e_done
