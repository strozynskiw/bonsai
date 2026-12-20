#!/usr/bin/env bash
# The /model picker modal opens over the chat and Esc returns cleanly. Needs an
# authorized provider — supplied by the isolated env (OPENAI_COMPATIBLE_*).
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "03_model_picker: /model open + Esc close"

provider_ready="$E2E_HOME/provider-url"
E2E_LONG_MODEL_IDS=1 python3 "$E2E_LIB_DIR/mock_streaming_provider.py" "$provider_ready" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
tui_start 140 40 || e2e_done

echo "/model opens the picker:"
tui_keys "/model" Enter
expect "picker modal renders"     "Models"
expect "picker shows key hints"   "Esc cancel"

# The revision must be on the arrow-marked row, not just in the footer.
tui_keys Left End Right
tui_keys "project-planner"
for size in 140x40 180x55 220x65; do
  tx resize-window -t "$E2E_SESSION" -x "${size%x*}" -y "${size#*x}"
  tui_keys End
  if wait_for '> proj.*-30' 5; then _pass "$size shows selected revision 30"
  else _fail "$size lost the final model"; fi
  tui_keys Up
  if wait_for '> proj.*-29' 5; then _pass "$size distinguishes revision 29"
  else _fail "$size lost the adjacent model"; fi
  tui_keys Home
  if wait_for '> proj.*-01' 5; then _pass "$size returns to the first match"
  else _fail "$size lost the first model"; fi
done

echo "Esc closes the picker, back to chat:"
tui_keys Escape
wait_for '(Coding|Planning) ·' 5 || true
forbid      "picker is gone"      "Esc cancel"
expect_meta "back in chat"        "Coding ·"

e2e_done
