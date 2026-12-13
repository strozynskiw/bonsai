#!/usr/bin/env bash
# Packaged as install.sh beside the matching Bonsai CLI and desktop app.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/desktop.sh
source "$here/scripts/desktop.sh"
target="$(target_triple)"
[[ -f "$here/TARGET" && "$(cat "$here/TARGET")" == "$target" ]] ||
  die "download the preview for $target and extract the entire archive"
[[ -f "$here/COMMIT" && "$(cat "$here/COMMIT")" =~ ^[0-9a-f]{40}$ ]] ||
  die "missing or invalid preview build ID"
install_preview_files "$here"
say "Installed Bonsai preview $(cat "$here/COMMIT")"
say "In your project, run bonsai for first-time setup, then bonsai ui or bonsai web."
