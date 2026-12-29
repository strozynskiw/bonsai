#!/usr/bin/env bash
# Standalone Desktop. Never install or replace the public bonsai CLI.
#   scripts/desktop.sh dev [--fast] [FOLDER]   develop from this checkout
#   scripts/desktop.sh web [--fast] [FOLDER]   run the browser UI
#   scripts/desktop.sh install                 install Desktop from source
#   scripts/desktop.sh install --from-ci [ID]  install a successful master build
#   scripts/desktop.sh package                 build a native installer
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

install_mac_app() (
  local app="$1" dest="${BONSAI_APP_DIR:-}"
  [[ -x "$app/Contents/MacOS/bonsai-desktop" && -x "$app/Contents/MacOS/bonsai-agent" ]] || die "incomplete Bonsai app"
  codesign --verify --deep --strict "$app" || die "invalid Bonsai app signature"
  if [[ -z "$dest" ]]; then
    dest=/Applications
    [[ -d /Applications/Bonsai.app ]] || dest="$HOME/Applications"
  fi
  mkdir -p "$dest"
  if pgrep -fq "$dest/Bonsai.app/Contents/MacOS/bonsai-desktop"; then
    die "Quit Bonsai before installing Desktop"
  fi
  # Stage the complete bundle before replacing an existing installation.
  # Keep the temporary path available to EXIT after a failed copy or check.
  staged="$(mktemp -d "$dest/.bonsai-install.XXXXXX")"
  trap 'rm -rf "$staged"' EXIT
  ditto "$app" "$staged/Bonsai.app"
  codesign --verify --deep --strict "$staged/Bonsai.app" || die "staged app failed verification"
  rm -rf "$dest/Bonsai.previous.app"
  [[ ! -d "$dest/Bonsai.app" ]] || mv "$dest/Bonsai.app" "$dest/Bonsai.previous.app"
  if ! mv "$staged/Bonsai.app" "$dest/Bonsai.app"; then
    [[ ! -d "$dest/Bonsai.previous.app" ]] || mv "$dest/Bonsai.previous.app" "$dest/Bonsai.app"
    die "failed to install Bonsai"
  fi
  rmdir "$staged"
  trap - EXIT
  say "App: $dest/Bonsai.app (launch Bonsai to open a folder)"
)

install_linux_app() (
  # EXIT can run after Bash drops function locals on error. Keep stage
  # and helper in this subshell so cleanup cannot see a caller's paths.
  local binary="$1" agent="$2" lib
  [[ -x "$binary" && -x "$agent" ]] || die "incomplete Bonsai app"
  mkdir -p "$INSTALL_DIR"
  lib="$(cd "$INSTALL_DIR/.." && pwd -P)/lib/bonsai-desktop"
  # Reject both directory destinations before replacing either executable.
  [[ ! -d "$INSTALL_DIR/bonsai-desktop" ]] || die "$INSTALL_DIR/bonsai-desktop is a directory"
  [[ ! -d "$lib/bonsai-agent" ]] || die "$lib/bonsai-agent is a directory"
  mkdir -p "$lib"
  # Stage each file on the same filesystem as its destination. Preserve the
  # prior helper until the new shell has been installed successfully.
  stage="$(mktemp -d "$INSTALL_DIR/.bonsai-install.XXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  helper="$(mktemp -d "$lib/.bonsai-install.XXXXXX")"
  trap 'rm -rf "$stage" "$helper"' EXIT
  install -m755 "$binary" "$stage/app"
  install -m755 "$agent" "$helper/agent"
  if [[ -f "$lib/bonsai-agent" ]]; then
    ln "$lib/bonsai-agent" "$helper/previous"
  fi
  mv -f "$helper/agent" "$lib/bonsai-agent"
  if ! mv -f "$stage/app" "$INSTALL_DIR/bonsai-desktop"; then
    if [[ -f "$helper/previous" ]]; then
      mv -f "$helper/previous" "$lib/bonsai-agent"
    else
      rm -f "$lib/bonsai-agent"
    fi
    die "failed to install Bonsai"
  fi
  # XDG user installation: the app appears in GNOME/KDE launchers too.
  local data="${XDG_DATA_HOME:-$HOME/.local/share}" executable
  [[ "$data" == /* ]] || data="$HOME/.local/share"
  executable="$(cd "$INSTALL_DIR" && pwd)/bonsai-desktop"
  # Desktop Entry values are unescaped once, then Exec quoting is undone.
  executable="${executable//\\/\\\\\\\\}"
  executable="${executable//\"/\\\\\"}"
  executable="${executable//\$/\\\\\$}"
  executable="${executable//\`/\\\\\`}"
  executable="${executable//%/%%}"
  mkdir -p "$data/applications" "$data/icons/hicolor/128x128/apps"
  cp "$REPO/desktop/icons/128x128.png" "$data/icons/hicolor/128x128/apps/dev.bonsai.desktop.png"
  # GIO can probe env even when the real executable path contains %% escapes.
  cat > "$data/applications/dev.bonsai.desktop.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Bonsai
Comment=AI coding agent
Exec=env "$executable" %f
Icon=dev.bonsai.desktop
Terminal=false
Categories=Development;
EOF
  if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data/applications" || true
  fi
  say "App: $INSTALL_DIR/bonsai-desktop (launch Bonsai to open a folder)"
)

# A busy hdiutil create fails before Tauri attaches the image. Retry packaging
# once, without rebuilding Rust or repeating Developer ID signing/notarization.
bundle_desktop() (
  local bundles="$1" config="$2" status
  cd "$REPO/desktop"
  # The DMG bundler checks CI separately before asking for Finder automation.
  export CI=true
  local options=(--ci --bundles "$bundles" --config "$config")
  if [[ "$bundles" != app,dmg || -n "${APPLE_CERTIFICATE:-}${APPLE_SIGNING_IDENTITY:-}" ||
        -n "${APPLE_ID:-}${APPLE_API_KEY+x}${BONSAI_DESKTOP_UPDATER_PUBKEY:-}" ]]; then
    cargo tauri build "${options[@]}" -- --locked
    exit
  fi
  # The EXIT trap outlives function locals on macOS Bash 3.2.
  log="$(mktemp)"
  trap 'rm -f "$log"' EXIT
  cargo tauri build "${options[@]}" -- --locked 2>&1 | tee "$log" >&2 && exit 0
  status=$?
  case "$(tail -n 1 "$log")" in
    *'error running bundle_dmg.sh: '*'/bundle_dmg.sh: hdiutil: create failed - Resource busy`') ;;
    *) exit "$status" ;;
  esac
  say "macOS was busy creating the disk image. Retrying packaging once."
  sleep 5
  cargo tauri bundle "${options[@]}" --features bundled-agent
)

# The target is native. Tauri signs the macOS sidecar before signing the app.
build_desktop() {
  local mode="$1" triple version agent dest stem bundles tauri_version config
  # An unset Actions variable reaches the job as an empty string.
  if [[ -z "${BONSAI_DESKTOP_UPDATER_PUBKEY:-}" ]]; then
    unset BONSAI_DESKTOP_UPDATER_PUBKEY TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  fi
  if [[ -z "${APPLE_CERTIFICATE:-}" ]]; then
    unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
  fi
  if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then unset APPLE_SIGNING_IDENTITY; fi
  if [[ -z "${APPLE_ID:-}" ]]; then unset APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; fi
  triple="$(target_triple)"
  dest="$REPO/desktop/target/packages"
  agent="$REPO/target/release/bonsai"
  mkdir -p "$dest"
  cargo build --release --locked --manifest-path "$REPO/Cargo.toml"
  version="$(BONSAI_DOTENV=0 "$agent" --version)"
  version="${version#bonsai }"
  grep -Fqx "version = \"$version\"" "$REPO/desktop/Cargo.toml" || die "Desktop and agent versions differ"
  stem="$dest/bonsai-desktop-v$version-$triple"
  if [[ "$(uname -s)" == Linux ]]; then
    cargo build --locked --release --features bundled-agent --manifest-path "$REPO/desktop/Cargo.toml"
    local native="$REPO/desktop/target/release/bonsai-desktop"
    if [[ "$mode" == install ]]; then
      install_linux_app "$native" "$agent"
      return
    fi
    "$REPO/scripts/package-desktop-deb.sh" "$native" "$agent" "$version" "$stem.deb"
    [[ -n "${BONSAI_DESKTOP_UPDATER_PUBKEY:-}" ]] || return 0
    bundles=appimage
  else
    bundles=app
    if [[ "$mode" == package ]]; then bundles=app,dmg; fi
    mkdir -p "$REPO/desktop/target/sidecars"
    install -m755 "$agent" "$REPO/desktop/target/sidecars/bonsai-agent-$triple"
  fi
  tauri_version="$(cat "$REPO/desktop/tauri-cli.version")"
  if [[ "$(cargo tauri --version 2>/dev/null || true)" != "tauri-cli $tauri_version" ]]; then
    cargo install tauri-cli --version "=$tauri_version" --locked
  fi
  config="$REPO/desktop/target/desktop-bundle.json"
  python3 - "$agent" > "$config" <<'PY'
import json, os, sys
bundle = {"active": True}
if sys.platform == "darwin":
    bundle["externalBin"] = ["target/sidecars/bonsai-agent"]
    if not os.environ.get("APPLE_SIGNING_IDENTITY") and not os.environ.get("APPLE_CERTIFICATE"):
        bundle["macOS"] = {"signingIdentity": "-"}
else:
    bundle["linux"] = {"appimage": {"files": {"/usr/lib/bonsai-desktop/bonsai-agent": sys.argv[1]}}}
config = {"bundle": bundle}
if key := os.environ.get("BONSAI_DESKTOP_UPDATER_PUBKEY"):
    bundle["createUpdaterArtifacts"] = True
    config["plugins"] = {"updater": {"pubkey": key, "requireSignedVersion": True}}
print(json.dumps(config))
PY
  bundle_desktop "$bundles" "$config"
  local bundle="$REPO/desktop/target/release/bundle"
  if [[ "$(uname -s)" == Darwin ]]; then
    local app="$bundle/macos/Bonsai.app"
    test -x "$app/Contents/MacOS/bonsai-agent"
    codesign --verify --deep --strict "$app"
    if [[ "$mode" == install ]]; then
      install_mac_app "$app"
      return
    fi
    local arch="${triple%%-*}"
    if [[ "$arch" == x86_64 ]]; then arch=x64; fi
    cp "$bundle/dmg/Bonsai_${version}_${arch}.dmg" "$stem.dmg"
    if [[ -n "${BONSAI_DESKTOP_UPDATER_PUBKEY:-}" ]]; then
      cp "$app.tar.gz" "$stem.app.tar.gz"
      cp "$app.tar.gz.sig" "$stem.app.tar.gz.sig"
    fi
  else
    local appimage_arch=aarch64
    if [[ "$triple" == x86_64-* ]]; then appimage_arch=amd64; fi
    cp "$bundle/appimage/Bonsai_${version}_${appimage_arch}.AppImage" "$stem.AppImage"
    cp "$bundle/appimage/Bonsai_${version}_${appimage_arch}.AppImage.sig" "$stem.AppImage.sig"
  fi
}

install_from_ci() (
  # Keep work in the subshell for the EXIT trap, as in install_linux_app.
  local run="${1:-}" target commit
  target="$(target_triple)"
  command -v gh >/dev/null || die "the GitHub CLI (gh) is needed"
  if [[ -z "$run" ]]; then
    run="$(gh run list --repo "$GITHUB_REPO" --workflow rust.yml --branch master \
      --event push --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
    [[ -n "$run" ]] || die "no successful CI run on master yet"
  fi
  [[ "$run" =~ ^[0-9]+$ ]] || die "expected a numeric GitHub Actions run ID"
  commit="$(gh api "repos/$GITHUB_REPO/actions/runs/$run" --jq \
    'select(.path == ".github/workflows/rust.yml" and .event == "push" and .head_branch == "master" and .conclusion == "success") | .head_sha')"
  [[ "$commit" =~ ^[a-f0-9]{40}$ ]] || die "expected a successful Rust workflow push to master"
  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  gh run download "$run" --repo "$GITHUB_REPO" --name "bonsai-desktop-$target" --dir "$work" \
    || die "no Desktop build for $target in run $run. Run scripts/desktop.sh install to build locally."
  [[ "$(cat "$work/COMMIT")" == "$commit" ]] || die "app commit does not match the selected build"
  if [[ "$(uname -s)" == Darwin ]]; then
    hdiutil attach -nobrowse -readonly -mountpoint "$work/mount" "$work/"*.dmg
    trap 'hdiutil detach "$work/mount" && rm -rf "$work"' EXIT
    install_mac_app "$work/mount/Bonsai.app"
  else
    dpkg-deb -x "$work/"*.deb "$work/pkg"
    local app="$work/pkg/usr/bin/bonsai-desktop" agent="$work/pkg/usr/lib/bonsai-desktop/bonsai-agent" libs
    [[ -x "$app" && -x "$agent" ]] || die "incomplete Bonsai app"
    libs="$(ldd "$app" "$agent" 2>&1)" || die "could not check Linux runtime libraries: $libs"
    [[ "$libs" != *"not found"* ]] || die "missing Linux runtime libraries: $libs"
    install_linux_app "$app" "$agent"
  fi
)

main() {
  case "${1:-}" in
    dev) shift; cmd_dev "$@" ;;
    web) shift; cmd_web "$@" ;;
    package) build_desktop package ;;
    install)
      shift
      if [[ "${1:-}" == --from-ci ]]; then shift; install_from_ci "$@"; else build_desktop install; fi
      ;;
    *) sed -n '2,7p' "$0"; exit 2 ;;
  esac
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
