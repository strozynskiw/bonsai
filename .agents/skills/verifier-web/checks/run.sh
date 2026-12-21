#!/usr/bin/env bash
# Run every web UI check against the embedded assets (or the dir in $1).
# Needs Node 20+; no npm packages.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
assets="${1:-$here/../../../../src/server/ui/assets}"
assets="$(cd "$assets" && pwd)"
[[ -f "$assets/app.js" ]] || { echo "Missing $assets/app.js" >&2; exit 2; }
failed=0
for check in "$here"/*.mjs; do
  name="$(basename "$check" .mjs)"
  if out="$(node "$check" "$assets" 2>&1)"; then
    echo "ok   $name"
  else
    echo "FAIL $name"
    printf '%s\n' "$out" | tail -20 | sed 's/^/     /'
    failed=1
  fi
done
exit "$failed"
