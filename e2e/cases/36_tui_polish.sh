#!/usr/bin/env bash
# Exercise first-run skip and grouped settings through the real terminal UI.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "36_tui_polish: onboarding skip and grouped settings"

E2E_NO_PROVIDER=1
tui_start 50 12 "Welcome to Bonsai" keep || e2e_done
expect "skip is discoverable in a small terminal" "S skip setup"
tui_keys s
expect_meta "one key skips setup and focuses the composer" "Coding ·"
forbid "skipping closes onboarding" "Welcome to Bonsai"
tui_quit || e2e_done
E2E_NO_PROVIDER=

# Keep onboarding open if it regresses: the normal driver's automatic Esc
# would otherwise hide a failure to persist the skip.
tui_start 140 38 '(Coding|Planning) ·' keep || e2e_done
forbid "skipped setup stays dismissed after restarting" "Welcome to Bonsai"
# The trust question can open a moment after the first screen.
expect "the trust question opens" "Workspace trust"
tui_keys Escape
forbid "Escape closes the trust question" "Workspace trust"
tui_keys "/settings" Enter
for section in Model Safety Appearance Chats; do
  expect "settings groups include $section" "$section"
done
expect "budgets start collapsed" "[+] Budgets"
expect "session alerts start collapsed" "[+] Session alerts"
tui_keys Home
expect "settings starts on a control rather than a header" "> model"
tui_keys Down Down Down
expect "settings navigation skips the Safety header" "> autonomy"
tui_keys Home Down Down Down Down Down Down Down Down
expect "theme is selectable under Appearance" "> theme"
tui_keys Enter
expect "theme action opens the theme picker" "Themes"
tui_keys Escape
expect "picker returns to settings" "Settings"
tui_keys Home Down Down Down Down Down Down Down Down Down
expect "vim mode is selectable under Chats" "> vim mode"
tui_keys Down Down Down
expect "budget section can receive focus" "> [+] Budgets"
tui_keys Enter
expect "budget section expands" "[-] Budgets"
tui_keys Enter
expect "budget section collapses again" "[+] Budgets"

tx resize-window -t "$E2E_SESSION" -x 90 -y 20
tx resize-pane -t "$E2E_SESSION" -x 90 -y 20
tui_keys End
expect "narrow settings reach the last group" "> [+] Session alerts"
tui_keys Home Down Down Down Down Down Down
expect "narrow settings retain the current group header" "Safety"
expect "narrow settings retain the selected control" "> sandbox network"
expect "narrow settings retain the close hint" "Esc"
tui_keys Home
expect "narrow settings can return to the first control" "> model"
tui_keys Escape
expect_meta "closing settings restores chat" "Coding ·"
tui_quit
e2e_done
