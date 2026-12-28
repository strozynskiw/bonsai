#!/usr/bin/env bash
# Boots the real binary against the isolated env and proves it lands in the
# chat view (not an error / empty state), with the composer meta line present.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "00_startup: boots to chat"
E2E_OPENCODE_API_KEY=""
# With one provider connected bonsai starts on that one, so connect none here.
E2E_NO_PROVIDER=1
mkdir -p "$E2E_HOME/project"
cd "$E2E_HOME/project" || exit 1

quit_compact_view() {
  # Bonsai ignores typing while the composer is hidden. Bring it back
  # before /quit so the verifier can finish the current launch cleanly.
  tx resize-window -t "$E2E_SESSION" -x 140 -y 40
  expect_meta "resizing brings the composer back" "Coding ·"
  tui_quit
}

echo "wide terminal (140x40): full chat view"
tui_start 140 40 || e2e_done
expect      "welcome banner renders"   "Welcome to bonsai"
expect_meta "agent axis is shown"      "Coding ·"
expect_meta "active model needs authorization" "⚠ not authorized"
forbid      "no panic in pane"         "panicked"

# A fresh session can show its empty ledger before the token counter is warm.
tui_keys "/episodes" Enter
expect "episode picker is available at startup" "No episodes tracked yet"
forbid "no missing report error" "Context report is not available"
tui_keys Escape
tui_quit || e2e_done

echo "short terminal (120x8): compact header pill instead of composer"
# The meta line is hidden on short terminals, so wait on the header instead.
tui_start 120 8 "✦ bonsai" || e2e_done
expect "compact authorization warning" "⚠ not authorized"
expect "compact header names the app"  "bonsai"
quit_compact_view || e2e_done

unset E2E_NO_PROVIDER
echo "one connected provider: start on it"
tui_start 140 40 || e2e_done
expect_meta "the connected provider's model is active" "mock-model"
forbid "nothing to authorize" "⚠ not authorized"
tx resize-window -t "$E2E_SESSION" -x 49 -y 18
expect "a new task is the first action" "Describe a task"
expect "prior sessions are visible" "/sessions"
expect "the work panel is visible" "/work"
expect "diffs are visible" "/changes"
forbid "provider setup is below the fold" "/authorize"
tui_quit || e2e_done

echo "short terminal (120x8): authorized model"
E2E_OPENCODE_API_KEY="enabled" tui_start 120 8 "✦ bonsai" || e2e_done
expect "compact ready pill" "● ready"
forbid "no authorization warning for the authorized model" "⚠ not authorized"
quit_compact_view || e2e_done

echo "offline launch with interrupted catalog download"
mkdir -p "$E2E_BONSAI_HOME/cache"
printf '{"unfinished":' > "$E2E_BONSAI_HOME/cache/models-dev.json"
tui_start 140 40 || e2e_done
expect_meta "damaged catalog keeps the local model active" "Coding · mock-model"
(( E2E_FAIL == 0 )) || e2e_done
tui_keys "/model" Enter
expect "picker opens despite damaged metadata" "Filter models:"
tui_keys Left End Right
tui_keys "mock-model"
expect "configured provider remains available" "OpenAI Compatible · mock-model"
tui_keys Escape
expect_gone "model picker closes" "Filter models:"
(( E2E_FAIL == 0 )) || e2e_done
# The picker works before the local tokenizer is warm. Wait for the first
# usage reading before opening the live context preview.
if ! wait_for 'ctx [0-9]+%' "$E2E_STARTUP_WAIT"; then
  _fail "initial context usage did not appear"
  e2e_done
fi
tui_keys "/ctx" Enter
expect "initial context report shows available space" "Free space"
# Do not queue /quit into a delayed modal. Its q key closes the report
# and can leave the rest of the command in the composer.
(( E2E_FAIL == 0 )) || e2e_done
tui_keys Escape
expect_gone "context report closes before quit" "Free space"
(( E2E_FAIL == 0 )) || e2e_done
tui_quit

e2e_done
