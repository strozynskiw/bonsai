#!/usr/bin/env bash
# Optional tmux driver for the same isolated launch as the PTY workflow.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"
TMUX_BIN="$(command -v tmux || echo /opt/homebrew/bin/tmux)"
SOCK="${BONSAI_TMUX_SOCK:-bonsai-verify}"
SESSION="bonsai-verifier-tui"
BIN="${BONSAI_BIN:-$ROOT/target/debug/bonsai}"
WAIT="${WAIT:-1}"
META='(Coding|Planning) ·'

tx() { "$TMUX_BIN" -L "$SOCK" "$@"; }
pane() { tx capture-pane -t "=$SESSION:" -p "$@"; }
stop() {
  if tx has-session -t "=$SESSION" 2>/dev/null; then
    tx kill-session -t "=$SESSION"
  fi
}

# Onboarding is optional. Only dismiss a recognized welcome screen.
wait_chat() {
  local text dismissed=0 deadline=$((SECONDS + ${BONSAI_STARTUP_WAIT:-20}))
  while (( SECONDS < deadline )); do
    text="$(pane)" || return 1
    if grep -qaE "$META" <<<"$text"; then return 0; fi
    if (( !dismissed )) && grep -qaF "Welcome to Bonsai" <<<"$text"; then
      tx send-keys -t "=$SESSION:" Escape
      dismissed=1
    fi
    sleep 0.2
  done
  return 1
}

case "${1:-}" in
  start)
    if [[ -n "${BONSAI_LAUNCH_ENV:-}" ]]; then
      echo "BONSAI_LAUNCH_ENV cannot be passed into the isolated verifier." >&2
      exit 2
    fi
    [[ -x "$BIN" ]] || { echo "Missing binary: $BIN. Run cargo build --locked." >&2; exit 2; }
    if [[ "$BIN" != /* ]]; then BIN="$PWD/$BIN"; fi
    # Pass separate arguments so tmux execs the wrapper without a shell.
    tx new-session -d -s "$SESSION" -c "$ROOT" -x "${2:-140}" -y "${3:-40}" \
      "$ROOT/e2e/verifier.sh" --binary "$BIN"
    if ! wait_chat; then
      echo "Chat view did not render." >&2
      pane >&2 || true
      stop
      exit 1
    fi
    ;;
  keys)
    shift
    args=()
    for key in "$@"; do
      if [[ "$key" == S-Tab ]]; then key=$'\033[Z'; fi
      args+=("$key")
    done
    tx send-keys -t "=$SESSION:" -- "${args[@]}"
    sleep "$WAIT"
    ;;
  text) pane ;;
  ansi) pane -e ;;
  line) pane | grep -aE -- "${2:-.}" ;;
  stop) stop ;;
  *)
    echo "usage: tui.sh {start [cols rows]|keys <keys...>|text|ansi|line <regex>|stop}" >&2
    exit 2 ;;
esac
