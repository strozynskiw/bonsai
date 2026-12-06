#!/usr/bin/env bash
# Re-render the PNG references from the .dc.html mockup sources.
# Requires Google Chrome. Usage: ui-design/mockups/render.sh
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
chrome="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"

shots=(
  a-console:1440:900
  a2-console-calm:1440:900
  b-focus:1440:900
  c-mission-control:1440:900
  d-review:1440:960
  d2-review-comments:1440:960
  e-mobile:390:844
  f-plan-canvas:1440:960
)

for entry in "${shots[@]}"; do
  IFS=: read -r name width height <<< "$entry"
  profile="$(mktemp -d)"
  "$chrome" --headless --disable-gpu --user-data-dir="$profile" \
    --allow-file-access-from-files --hide-scrollbars \
    --force-device-scale-factor=1 --window-size="$width,$height" \
    --virtual-time-budget=4000 \
    --screenshot="$here/$name.png" "file://$here/$name.dc.html" \
    > /dev/null 2>&1 < /dev/null
  rm -rf "$profile"
  echo "rendered $name.png (${width}x${height})"
done
