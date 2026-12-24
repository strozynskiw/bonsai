#!/usr/bin/env bash
# /quit tears down the app cleanly: the bonsai process exits, so the tmux pane
# (which exec'd it) dies. A hang or panic-on-exit would leave the pane alive.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "05_quit: /quit exits the process"

tui_start 140 40 || e2e_done

echo "/quit ends the session:"
tui_quit

e2e_done
