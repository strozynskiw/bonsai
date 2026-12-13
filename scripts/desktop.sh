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
#           or $BONSAI_INSTALL_DIR/bonsai-desktop as a native executable (Linux)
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
  elif [[ -z "$found" ]]; then
    # shellcheck disable=SC2016 # Print the literal $PATH for the user's shell.
    printf 'Add the CLI to your shell PATH: export PATH="%s:$PATH"\n' "$INSTALL_DIR" >&2
  fi
}

install_mac_app() {
  local app="$1" dest="${BONSAI_APP_DIR:-}"
  if [[ -z "$dest" ]]; then
    dest=/Applications
    [[ -d /Applications/Bonsai.app ]] || dest="$HOME/Applications"
  fi
  mkdir -p "$dest"
  if pgrep -fq "$dest/Bonsai.app/Contents/MacOS/bonsai-desktop"; then
    say "Quitting the running Bonsai app"
    osascript -e 'quit app "Bonsai"' >/dev/null 2>&1 || true
    for _ in $(seq 1 50); do pgrep -fq "$dest/Bonsai.app/Contents/MacOS/bonsai-desktop" || break; sleep 0.2; done
  fi
  # Stage the complete bundle before replacing an existing installation.
  local staged
  staged="$(mktemp -d "$dest/.bonsai-install.XXXXXX")"
  ditto "$app" "$staged/Bonsai.app"
  # Keep download quarantine intact. Local builds and previews use an
  # ad-hoc signature, which does not establish a publisher identity.
  codesign --force --deep --sign - "$staged/Bonsai.app" >/dev/null 2>&1 || true
  rm -rf "$dest/Bonsai.previous.app"
  [[ ! -d "$dest/Bonsai.app" ]] || mv "$dest/Bonsai.app" "$dest/Bonsai.previous.app"
  mv "$staged/Bonsai.app" "$dest/Bonsai.app"
  rmdir "$staged"
  say "App: $dest/Bonsai.app (open a folder with \`bonsai ui\`)"
}

install_linux_app() {
  local binary="$1"
  mkdir -p "$INSTALL_DIR"
  cp "$binary" "$INSTALL_DIR/bonsai-desktop.new"
  chmod 755 "$INSTALL_DIR/bonsai-desktop.new"
  mv -f "$INSTALL_DIR/bonsai-desktop.new" "$INSTALL_DIR/bonsai-desktop"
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
  say "App: $INSTALL_DIR/bonsai-desktop (open a folder with \`bonsai ui\`)"
}

install_from_source() {
  local TAURI_CLI_VERSION
  TAURI_CLI_VERSION="$(cat "$REPO/desktop/tauri-cli.version")"
  command -v cargo >/dev/null || die "cargo is needed"
  if [[ "$(uname -s)" == Linux ]]; then
    if ! command -v pkg-config >/dev/null \
      || ! pkg-config --exists gtk+-3.0 webkit2gtk-4.1 ayatana-appindicator3-0.1 librsvg-2.0; then
      die "install the Linux native prerequisites first; see $REPO/docs/desktop.md#linux-prerequisites"
    fi
  fi
  if [[ "$(cargo tauri --version 2>/dev/null || true)" != "tauri-cli $TAURI_CLI_VERSION" ]]; then
    say "Installing the Tauri $TAURI_CLI_VERSION build tool"
    cargo install tauri-cli --version "=$TAURI_CLI_VERSION" --locked
  fi
  say "Building the CLI (release)"
  cargo build --release --locked --manifest-path "$REPO/Cargo.toml"
  say "Building the desktop app (release)"
  if [[ "$(uname -s)" == Darwin ]]; then
    (cd "$REPO/desktop" && cargo tauri build --ci --bundles app -- --locked)
  else
    # A local native install uses the system WebKitGTK already needed to
    # build it. Reserve AppImages for distributable release bundles.
    (cd "$REPO/desktop" && cargo tauri build --ci --no-bundle -- --locked)
  fi
  install_cli "$REPO/target/release/bonsai"
  if [[ "$(uname -s)" == Darwin ]]; then
    install_mac_app "$REPO/desktop/target/release/bundle/macos/Bonsai.app"
  else
    install_linux_app "$REPO/desktop/target/release/bonsai-desktop"
  fi
}

install_preview() {
  local archive="$1" work="$2" commit="$3"
  tar -xzf "$archive" -C "$work"
  [[ -f "$work/COMMIT" && "$(cat "$work/COMMIT")" == "$commit" ]] || die "preview commit does not match the selected build"
  install_preview_files "$work"
}

# Used by both the Actions downloader and the offline archive installer.
install_preview_files() {
  local work="$1" app libs
  # Check both halves before touching an existing installation.
  app="$work/bonsai-desktop"
  if [[ "$(uname -s)" == Darwin ]]; then
    app="$work/Bonsai.app/Contents/MacOS/bonsai-desktop"
  fi
  [[ -f "$app" && -x "$app" && -f "$work/bonsai" && -x "$work/bonsai" ]] || die "preview is missing the executable app or CLI"
  if [[ "$(uname -s)" == Linux ]]; then
    [[ -f "$REPO/desktop/icons/128x128.png" ]] || die "missing desktop icon; extract the entire preview"
    libs="$(LC_ALL=C ldd "$app" 2>&1)" || die "cannot load the Linux preview: $libs"
    [[ "$libs" != *"not found"* ]] || die "missing Linux runtime libraries; see https://github.com/strozynskiw/bonsai#install-the-desktop-preview-without-compiling
$libs"
  fi
  "$work/bonsai" --version >/dev/null || die "preview CLI cannot run on this system"
  install_cli "$work/bonsai"
  if [[ "$(uname -s)" == Darwin ]]; then
    install_mac_app "$work/Bonsai.app"
  else
    install_linux_app "$app"
  fi
}

install_from_ci() {
  local run="${1:-}" target name work commit
  target="$(target_triple)"
  case "$target" in
    aarch64-apple-darwin|x86_64-unknown-linux-gnu) ;;
    *) die "no preview for $target; run scripts/desktop.sh install to build locally" ;;
  esac
  command -v gh >/dev/null || die "the GitHub CLI (gh) is needed"
  name="bonsai-desktop-preview-$target"
  if [[ -z "$run" ]]; then
    run="$(gh run list --repo "$GITHUB_REPO" --workflow rust.yml --branch master \
      --event push --status success --limit 1 --json databaseId --jq '.[0].databaseId')"
    [[ -n "$run" ]] || die "no successful CI run on master yet"
  fi
  [[ "$run" =~ ^[0-9]+$ ]] || die "expected a numeric GitHub Actions run ID"
  commit="$(gh api "repos/$GITHUB_REPO/actions/runs/$run" --jq \
    'select(.path == ".github/workflows/rust.yml" and .event == "push" and .head_branch == "master" and .conclusion == "success") | .head_sha')"
  [[ "$commit" =~ ^[a-f0-9]{40}$ ]] || die "run $run is not a successful Rust workflow push to master"
  work="$(mktemp -d)"
  # Capture the local variable now; it is out of scope when EXIT runs.
  # shellcheck disable=SC2064
  trap "$(printf 'rm -rf %q' "$work")" EXIT
  say "Downloading $name from run $run"
  gh run download "$run" --repo "$GITHUB_REPO" --name "$name" --dir "$work" \
    || die "cannot download $name from run $run; run scripts/desktop.sh install to build locally"
  install_preview "$work/$name.tar.gz" "$work" "$commit"
  echo "Installed the master preview from https://github.com/$GITHUB_REPO/actions/runs/$run" >&2
}

main() {
case "${1:-}" in
  dev) shift; cmd_dev "$@" ;;
  web) shift; cmd_web "$@" ;;
  install)
    shift
    if [[ "${1:-}" == --from-ci ]]; then shift; install_from_ci "$@"; else install_from_source; fi
    ;;
  *) sed -n '2,20p' "$0"; exit 2 ;;
esac
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
