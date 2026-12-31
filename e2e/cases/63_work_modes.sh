#!/usr/bin/env bash
# One choice for how much goes out with each request: /smol, /tiny and /pure.
# Regression guard: leaving Pure must return to the saved mode.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "63_work_modes: /smol, /tiny, /pure"

tui_start 140 40 || e2e_done

echo "Full shows no marker:"
expect_meta "an agent is shown"        "Coding ·"
forbid_meta "no mode marker"           "· smol"

echo "each command switches the one choice:"
tui_keys "/smol on" Enter
expect_meta "smol marker"              "· smol"
tui_keys "/tiny" Enter
expect_meta "tiny marker"              "· tiny"
forbid_meta "tiny replaces smol"       "· smol"

echo "Pure lasts until it is turned off:"
tui_keys "/pure on" Enter
expect_meta "pure marker"              "· pure"
forbid_meta "pure replaces tiny"       "· tiny"
tui_keys "/pure off" Enter
expect_meta "back to the saved mode"   "· tiny"
forbid_meta "pure is gone"             "· pure"

echo "off returns to Full:"
tui_keys "/tiny off" Enter
forbid_meta "no tiny marker"           "· tiny"
forbid_meta "no smol marker"           "· smol"

e2e_done
