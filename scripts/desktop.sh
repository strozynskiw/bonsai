#!/usr/bin/env bash
# Try and install the bonsai desktop app with the CLI it runs.
#
#   scripts/desktop.sh dev [--fast] [FOLDER]
#                                        build both and open FOLDER (default: .): debug,
#                                        or --fast for near-release speed (profile `fast`)
#   scripts/desktop.sh web [--fast] [FOLDER]
#                                        the same UI in your browser (bonsai web)
#   scripts/desktop.sh install           build from this checkout (release) and install
#   scripts/desktop.sh install --from-ci [RUN_ID]
#                                        install the preview CI built from master
#                                        (latest successful run unless RUN_ID; needs gh)
#
# The app is a window around the web UI that the CLI serves, so what you see
# is the CLI's version. Installing therefore replaces both:
#   CLI  -> $BONSAI_INSTALL_DIR/bonsai (default ~/.local/bin; the old one is
#           kept as bonsai.previous)
#   app  -> /Applications/Bonsai.app if it is there, else ~/Applications (macOS),
#           or $BONSAI_INSTALL_DIR/bonsai-desktop as an AppImage (Linux)
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL_DIR="${BONSAI_INSTALL_DIR:-$HOME/.local/bin}"
GITHUB_REPO="${BONSAI_GITHUB_REPO:-strozynskiw/bonsai}"

die() { echo "error: $*" >&2; exit 1; }
say() { echo "==> $*" >&2; }

target_triple() {
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) echo aarch64-apple-darwin ;;
    Darwin-x86_64) echo x86_64-apple-darwin ;;
    Linux-x86_64) echo x86_64-unknown-linux-gnu ;;
    Linux-aarch64) echo aarch64-unknown-linux-gnu ;;
    *) die "unsupported platform $(uname -s) $(uname -m)" ;;
  esac
}

cmd_dev() {
  local fast=0
  [[ "${1:-}" == --fast ]] && { fast=1; shift; }
  local folder="${1:-.}"
  [[ -d "$folder" ]] || die "no folder $folder"
  folder="$(cd "$folder" && pwd)"
  if (( fast == 0 )); then
    # `bonsai ui` in a debug build rebuilds desktop/ and runs it in the
    # foreground against this debug CLI; Ctrl+C quits it and its servers.
    cd "$folder"
    exec cargo run --locked --manifest-path "$REPO/Cargo.toml" -- ui
  fi
  say "Building the CLI and the app (profile fast)"
  cargo build --locked --profile fast --manifest-path "$REPO/Cargo.toml"
  cargo build --locked --profile fast --manifest-path "$REPO/desktop/Cargo.toml"
  # Run the app in the foreground on this CLI. BONSAI_DESKTOP_DEV keeps a
  # running installed app from taking the launch over.
  cd "$folder"
  BONSAI_DESKTOP_DEV=1 BONSAI_BIN="$REPO/target/fast/bonsai" \
    exec "$REPO/desktop/target/fast/bonsai-desktop" "$folder"
}

cmd_web() {
  local profile=dev
  [[ "${1:-}" == --fast ]] && { profile=fast; shift; }
  local folder="${1:-.}"
  [[ -d "$folder" ]] || die "no folder $folder"
  cd "$folder"
  exec cargo run --locked --profile "$profile" --manifest-path "$REPO/Cargo.toml" -- web
}

install_cli() {
  local binary="$1"
  mkdir -p "$INSTALL_DIR"
  if [[ -x "$INSTALL_DIR/bonsai" ]]; then
    cp -p "$INSTALL_DIR/bonsai" "$INSTALL_DIR/bonsai.previous"
  fi
  # Copy then rename, so a running bonsai keeps its old file.
  cp "$binary" "$INSTALL_DIR/bonsai.new"
  chmod 755 "$INSTALL_DIR/bonsai.new"
  mv -f "$INSTALL_DIR/bonsai.new" "$INSTALL_DIR/bonsai"
  say "CLI: $INSTALL_DIR/bonsai ($("$INSTALL_DIR/bonsai" --version 2>/dev/null || echo installed))"
  local found
  found="$(command -v bonsai || true)"
  if [[ -n "$found" && "$found" != "$INSTALL_DIR/bonsai" ]]; then
    echo "note: \`bonsai\` on your PATH is $found, not this one; put $INSTALL_DIR first" >&2
  fi
}

install_mac_app() {
  local app="$1" dest=/Applications
  [[ -d /Applications/Bonsai.app ]] || dest="$HOME/Applications"
  mkdir -p "$dest"
  if pgrep -xq bonsai-desktop; then
    say "Quitting the running Bonsai app"
    osascript -e 'quit app "Bonsai"' >/dev/null 2>&1 || true
    for _ in $(seq 1 50); do pgrep -xq bonsai-desktop || break; sleep 0.2; done
  fi
  rm -rf "$dest/Bonsai.app"
  ditto "$app" "$dest/Bonsai.app"
  # Builds without a Developer ID are ad-hoc signed; re-sign after copying
  # and drop the download quarantine so Gatekeeper does not block it.
  codesign --force --deep --sign - "$dest/Bonsai.app" >/dev/null 2>&1 || true
  xattr -dr com.apple.quarantine "$dest/Bonsai.app" 2>/dev/null || true
  say "App: $dest/Bonsai.app (open a folder with \`bonsai ui\`)"
}

install_linux_app() {
  local appimage="$1"
  mkdir -p "$INSTALL_DIR"
  cp "$appimage" "$INSTALL_DIR/bonsai-desktop.new"
  chmod 755 "$INSTALL_DIR/bonsai-desktop.new"
  mv -f "$INSTALL_DIR/bonsai-desktop.new" "$INSTALL_DIR/bonsai-desktop"
  say "App: $INSTALL_DIR/bonsai-desktop (open a folder with \`bonsai ui\`)"
}

install_from_source() {
  command -v cargo >/dev/null || die "cargo is needed"
  cargo tauri --version >/dev/null 2>&1 \
    || die "the Tauri CLI is needed: cargo install tauri-cli --version '^2' --locked"
  say "Building the CLI (release)"
  cargo build --release --locked --manifest-path "$REPO/Cargo.toml"
  say "Building the desktop app (release)"
  local bundles=app
  [[ "$(uname -s)" == Linux ]] && bundles=appimage
  (cd "$REPO/desktop" && cargo tauri build --bundles "$bundles" -- --locked)
  install_cli "$REPO/target/release/bonsai"
  if [[ "$(uname -s)" == Darwin ]]; then
    install_mac_app "$REPO/desktop/target/release/bundle/macos/Bonsai.app"
  else
    local image
    image="$(ls "$REPO"/desktop/target/release/bundle/appimage/*.AppImage | head -1)"
    install_linux_app "$image"
  fi
}

install_from_ci() {
  local run="${1:-}" target name work
  command -v gh >/dev/null || die "the GitHub CLI (gh) is needed"
  target="$(target_triple)"
  name="bonsai-desktop-preview-$target"
  if [[ -z "$run" ]]; then
    run="$(gh run list --repo "$GITHUB_REPO" --workflow rust.yml --branch master \
      --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
    [[ -n "$run" ]] || die "no successful CI run on master yet"
  fi
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  say "Downloading $name from run $run"
  gh run download "$run" --repo "$GITHUB_REPO" --name "$name" --dir "$work" \
    || die "run $run has no $name artifact (previews are built for macOS on Apple Silicon, from master)"
  tar -xzf "$work/$name.tar.gz" -C "$work"
  install_cli "$work/bonsai"
  if [[ "$(uname -s)" == Darwin ]]; then
    install_mac_app "$work/Bonsai.app"
  else
    install_linux_app "$work/bonsai-desktop.AppImage"
  fi
  echo "Installed the master preview from https://github.com/$GITHUB_REPO/actions/runs/$run" >&2
}

case "${1:-}" in
  dev) shift; cmd_dev "$@" ;;
  web) shift; cmd_web "$@" ;;
  install)
    shift
    if [[ "${1:-}" == --from-ci ]]; then shift; install_from_ci "$@"; else install_from_source; fi
    ;;
  *) sed -n '2,20p' "$0"; exit 2 ;;
esac
