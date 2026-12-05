#!/usr/bin/env bash
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "33_skip_onboarding: skip after the credential step"
E2E_KEEP_ONBOARDING=1

tui_start 140 40 "Welcome to Bonsai" || e2e_done
tui_keys Enter
expect "provider step is visible" "Connect a provider"
expect "provider step advertises skip" "S skip setup"
tui_keys s
expect_meta "skip returns to chat" "Coding ·"
expect "manual configuration is explained" "Setup skipped. Use /authorize and /model"

tx send-keys -t "$E2E_SESSION" "/quit" Enter
for _ in {1..60}; do
  tui_alive || break
  sleep 0.1
done
tui_alive && _fail "TUI did not exit"
tui_start 140 40 || e2e_done
forbid "skip persists across relaunch" "Welcome to Bonsai"
e2e_done
