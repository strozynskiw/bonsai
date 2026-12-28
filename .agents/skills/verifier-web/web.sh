#!/usr/bin/env bash
# Run the real `bonsai web` against a scratch project, an isolated bonsai home
# and the scriptable mock model, so the web UI can be driven without touching
# the user's sessions, settings or provider credentials.
#
#   web.sh start [--fast|--release] [--no-build] [--agents N] [--untrusted]
#   web.sh ten [--release] [--no-build]   exercise two five-agent projects with WebKit
#   web.sh restart      new one-time sign-in link; sessions and files are kept
#   web.sh stop
#   web.sh status
#   web.sh api METHOD PATH [JSON]   call /api/experimental/v0 with the run's token
#   web.sh shell CMD... run a command inside the scratch project (git, ls, cat)
#   web.sh desktop [--no-build]     open the desktop app (Tauri) on the same run
#
# Runs live under target/web-verification/run-<time>; `current` points at the
# newest. Nothing outside that directory is written.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
RUNS="$REPO/target/web-verification"
CURRENT="$RUNS/current"

die() { echo "error: $*" >&2; exit 2; }

run_dir() {
  [[ -L "$CURRENT" ]] || die "no run; use: web.sh start"
  (cd "$CURRENT" && pwd -P)
}

alive() {
  local pid
  [[ -f "$1" ]] || return 1
  pid="$(cat "$1")"
  [[ "$pid" =~ ^[1-9][0-9]+$ ]] && kill -0 "$pid" 2>/dev/null
}

stop_pid() {
  local file="$1" signal="${2:-INT}"
  if alive "$file"; then
    # Stop every project server in this isolated app before the GUI exits.
    # Otherwise a restored project can retain its lock on the next launch.
    if [[ "$file" == */desktop.pid ]]; then
      local child
      while IFS= read -r child; do
        printf '%s\n' "$child" > "${file%/*}/sidecar.pid"
        stop_pid "${file%/*}/sidecar.pid"
      done < <(pgrep -P "$(cat "$file")" -x bonsai 2>/dev/null || true)
    fi
    kill -s "$signal" "$(cat "$file")" 2>/dev/null || true
    for _ in $(seq 1 50); do alive "$file" || break; sleep 0.1; done
    alive "$file" && kill -9 "$(cat "$file")" 2>/dev/null || true
  fi
  rm -f "$file"
}

# Fills ENV_ARGS with the run's whole environment: nothing is inherited
# except PATH (behind the opener shim), USER and LANG.
env_args() {
  local root="$1"
  ENV_ARGS=(
    HOME="$root/home"
    BONSAI_HOME="$root/bonsai"
    TMPDIR="$root/tmp"
    PATH="$root/shim:$PATH"
    USER="${USER:-verifier}"
    LANG="${LANG:-en_US.UTF-8}"
    BONSAI_DOTENV=0
    BONSAI_DISABLE_KEYRING=1
    BONSAI_DISABLE_MODELS_FETCH=1
    BONSAI_MEMORY_EMBEDDINGS=off
    BONSAI_PROVIDER=openai-compatible
    OPENAI_COMPATIBLE_MODEL=mock-model
    OPENAI_COMPATIBLE_API_KEY=synthetic-verifier-key
    OPENAI_COMPATIBLE_BASE_URL="$(cat "$root/mock-url")"
  )
}

start_mock() {
  local root="$1"
  rm -f "$root/mock-url"
  env -i PATH="$PATH" HOME="$root/home" TMPDIR="$root/tmp" \
    python3 "$HERE/mock_model.py" "$root/mock-url" > "$root/mock.log" 2>&1 &
  echo $! > "$root/mock.pid"
  for _ in $(seq 1 50); do [[ -s "$root/mock-url" ]] && break; sleep 0.1; done
  [[ -s "$root/mock-url" ]] || die "mock model did not start; see $root/mock.log"
}

launch_server() {
  local root="$1"
  rm -f "$root/url"
  : > "$root/web.log"
  env_args "$root"
  # exec keeps the recorded pid the server's own, so stop reaches it.
  (cd "$root/project" && exec env -i "${ENV_ARGS[@]}" "$(cat "$root/binary")" web \
     --agents "$(cat "$root/agents")" >> "$root/web.log" 2>&1 < /dev/null) &
  echo $! > "$root/web.pid"
  for _ in $(seq 1 300); do
    [[ -s "$root/url" ]] && return 0
    alive "$root/web.pid" || { tail -20 "$root/web.log" >&2; die "bonsai web exited"; }
    sleep 0.1
  done
  die "no sign-in link after 30 s; see $root/web.log"
}

trust_project() {
  local root="$1"
  python3 -I - "$root/bonsai/bonsai.db" "$root/project" <<'PYTHON'
import os, sqlite3, sys
path = os.path.realpath(sys.argv[2])
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("""INSERT INTO projects (path, display_name) VALUES (?, 'project')
        ON CONFLICT(path) DO NOTHING""", (path,))
    db.execute("""INSERT OR IGNORE INTO permission_rules
        (project_id, pattern, decision, scope, kind, created_at_ms)
        SELECT id, 'workspace.trust.v1', 'allow', 'project', 'workspace_trust',
        CAST(strftime('%s','now') AS INTEGER) * 1000 FROM projects WHERE path = ?""", (path,))
PYTHON
}

seed_project() {
  local dir="$1" home="${1%/*}/home"
  # The source project's ancestor rules apply up to HOME, including
  # for isolated workers. Stop there, before the enclosing checkout.
  mkdir -p "$home/project"
  ln -s home/project "$dir"
  cat > "$dir/README.md" <<'EOF'
# Scratch project

Seeded by the verifier-web skill. Agents may change anything here.

Reference: <script>untrusted text, never executable</script>
EOF
  cat > "$dir/calc.py" <<'EOF'
def add(a, b):
    return a + b
EOF
  local git_cmd=(env -i PATH="$PATH" HOME="$home" GIT_CONFIG_NOSYSTEM=1 git -C "$dir")
  "${git_cmd[@]}" init -q -b main
  "${git_cmd[@]}" add -A
  "${git_cmd[@]}" -c user.name=verifier -c user.email=verifier@localhost commit -qm init
  # One uncommitted change, so worktree snapshots have something to carry.
  printf '\ndef sub(a, b):\n    return a - b\n' >> "$dir/calc.py"
}

report() {
  local root="$1"
  cat <<EOF
run:      $root
project:  $root/project
log:      $root/web.log
sign-in:  $(cat "$root/url")
          (one-time link, valid ~2 minutes; \`web.sh restart\` makes a new one)
EOF
}

prepare_opener() {
  local root="$1" opener
  # The browser opener is a shim: it records the sign-in link instead.
  for opener in open xdg-open; do
    # The opener reads its own argument when the CLI invokes it.
    # shellcheck disable=SC2016
    printf '#!/bin/sh\nprintf "%%s" "$1" > "$HOME/../url"\n' > "$root/shim/$opener"
    chmod +x "$root/shim/$opener"
  done
}

cmd_start() (
  local profile=debug build=1 agents=3 trusted=1
  while (( $# )); do
    case "$1" in
      --release) profile=release ;;
      --fast) profile=fast ;;
      --no-build) build=0 ;;
      --agents) agents="${2:?--agents needs a number}"; shift ;;
      --untrusted) trusted=0 ;;
      *) die "unknown option $1" ;;
    esac
    shift
  done
  [[ "$agents" =~ ^[1-8]$ ]] || die "--agents must be between 1 and 8"
  if [[ -d "$CURRENT" ]] && { alive "$CURRENT/web.pid" || alive "$CURRENT/desktop.pid" || alive "$CURRENT/mock.pid"; }; then
    die "a run is active; web.sh stop first"
  fi
  if (( build )); then
    cargo build --locked --profile "$([[ $profile == debug ]] && echo dev || echo "$profile")" \
      --manifest-path "$REPO/Cargo.toml" >&2
  fi
  local binary="$REPO/target/$profile/bonsai"
  [[ -x "$binary" ]] || die "missing $binary"

  local root
  mkdir -p "$RUNS"
  root="$(mktemp -d "$RUNS/run-$(date +%Y%m%d-%H%M%S)-XXXXXXXX")"
  mkdir -p "$root"/{home,bonsai,tmp,shim}
  chmod 700 "$root" "$root/bonsai"
  root="$(cd "$root" && pwd -P)"
  echo "$binary" > "$root/binary"
  echo "$agents" > "$root/agents"
  ln -sfn "$root" "$CURRENT"

  prepare_opener "$root"

  seed_project "$root/project"

  # Fixture-only catalog: image input is explicit, never inferred from the name.
  mkdir -p "$root/bonsai/models"
  cat > "$root/bonsai/models/verifier.toml" <<'TOML'
[[targets]]
connection = "openai-compatible"
model = "mock-model"
features = ["tool-call", "attachment"]
pinned_fields = ["features"]

[[targets]]
connection = "openai-compatible"
model = "mock-text-model"
features = ["tool-call"]
pinned_fields = ["features"]
TOML

  trap 'stop_pid "$root/web.pid"; stop_pid "$root/mock.pid" TERM' EXIT
  start_mock "$root"

  launch_server "$root"
  if (( trusted )); then
    # Trust only this scratch project, in this run's own database, then
    # restart so the server starts from the trusted posture.
    trust_project "$root"
    stop_pid "$root/web.pid"
    launch_server "$root"
  fi
  report "$root"
  trap - EXIT
)

cmd_restart() {
  local root; root="$(run_dir)"
  stop_pid "$root/desktop.pid"
  stop_pid "$root/web.pid"
  alive "$root/mock.pid" || start_mock "$root"
  launch_server "$root"
  report "$root"
}

cmd_stop() {
  local root; root="$(run_dir)"
  stop_pid "$root/desktop.pid"
  stop_pid "$root/web.pid"
  # The background Python process inherits an ignored SIGINT from Bash.
  stop_pid "$root/mock.pid" TERM
  echo "stopped; files kept in $root"
}

cmd_status() {
  local root; root="$(run_dir)"
  echo "run:   $root"
  echo "app:   $(alive "$root/desktop.pid" && echo running || echo stopped)"
  echo "web:   $(alive "$root/web.pid" && echo running || echo stopped)"
  echo "mock:  $(alive "$root/mock.pid" && echo running || echo stopped)"
  cmd_shell git status --short | sed 's/^/       /'
}

cmd_api() (
  local root method path body base token_file header
  root="$(run_dir)"
  method="${1:?METHOD}"; path="${2:?PATH}"; body="${3:-}"
  [[ "$path" == /* ]] || die "API path must start with /"
  local line log="$root/web.log"
  if alive "$root/desktop.pid"; then log="$root/desktop.log"; fi
  line="$(grep -m1 'Experimental server' "$log")" || die "server not ready"
  base="$(sed -E 's/.*(http:[^;]*);.*/\1/' <<< "$line")"
  [[ "$base" =~ ^http://(127\.0\.0\.1|localhost|\[::1\]):[0-9]+$ ]] || die "expected a loopback server"
  token_file="$(sed -E 's/.* in (.*)$/\1/' <<< "$line")"
  header="$(mktemp "$root/tmp/auth.XXXXXX")"
  trap 'rm -f "$header"' EXIT
  [[ -s "$token_file" ]] || die "missing run token"
  printf 'Authorization: Bearer %s\n' "$(cat "$token_file")" > "$header"
  local args=(-q --noproxy '*' --globoff --fail-with-body --connect-timeout 5 --max-time 60 -sS -X "$method" -H @"$header")
  [[ -n "$body" ]] && args+=(-H 'Content-Type: application/json' --data "$body")
  curl "${args[@]}" "$base/api/experimental/v0$path"
  echo
)

# The desktop app runs its own `bonsai serve` per project, with the run's CLI
# and environment, so it shares the run's sessions, mock model and project.
cmd_desktop() {
  local root build=1
  root="$(run_dir)"
  [[ "${1:-}" == --no-build ]] && build=0
  if (( build )); then
    cargo build --locked --manifest-path "$REPO/desktop/Cargo.toml" >&2
  fi
  local app="$REPO/desktop/target/debug/bonsai-desktop"
  [[ -x "$app" ]] || die "missing $app"
  # Only one server may own the scratch checkout. Hand it off before
  # launching the app and read the new server's credentials in cmd_api.
  stop_pid "$root/desktop.pid"
  stop_pid "$root/web.pid"
  : > "$root/desktop.log"
  env_args "$root"
  # Preserve only the Linux desktop sockets required by GTK and D-Bus.
  if [[ "$(uname -s)" == Linux ]]; then
    local name
    for name in DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XAUTHORITY DBUS_SESSION_BUS_ADDRESS; do
      if [[ -n "${!name:-}" ]]; then ENV_ARGS+=("$name=${!name}"); fi
    done
  fi
  (cd "$root/project" && exec env -i "${ENV_ARGS[@]}" BONSAI_BIN="$(cat "$root/binary")" \
     "$app" "$root/project" >> "$root/desktop.log" 2>&1 < /dev/null) &
  echo $! > "$root/desktop.pid"
  for _ in $(seq 1 300); do
    grep -q 'Experimental server' "$root/desktop.log" && break
    alive "$root/desktop.pid" || die "desktop app exited; see $root/desktop.log"
    sleep 0.1
  done
  grep -q 'Experimental server' "$root/desktop.log" || die "desktop server not ready; see $root/desktop.log"
  echo "desktop app running (log: $root/desktop.log); drive it with computer use"
}

cmd_shell() {
  local root; root="$(run_dir)"
  env_args "$root"
  (cd "$root/project" && exec env -i "${ENV_ARGS[@]}" "$@")
}

# Separate from "current" so a check never stops another verifier run.
# Both servers use the scratch database, as they do under one desktop shell.
cmd_ten() (
  mkdir -p "$RUNS"
  RUNS="$(mktemp -d "$RUNS/ten-XXXXXXXX")"
  CURRENT="$RUNS/current"
  local second="$RUNS/second"
  trap 'stop_pid "$second/web.pid"; if [[ -L "$CURRENT" ]]; then cmd_stop; fi' EXIT
  cmd_start "$@" --agents 5 >/dev/null
  local first
  first="$(run_dir)"
  mkdir -p "$second"/{tmp,shim,home}
  ln -s "$first/bonsai" "$second/bonsai"
  cp "$first"/{binary,agents,mock-url} "$second/"
  prepare_opener "$second"
  seed_project "$second/project"
  trust_project "$second"
  launch_server "$second"
  node "$HERE/checks/ten-agents.cjs" "$first" "$second"
)

case "${1:-}" in
  ten) shift; cmd_ten "$@" ;;
  start) shift; cmd_start "$@" ;;
  restart) cmd_restart ;;
  stop) cmd_stop ;;
  status) cmd_status ;;
  api) shift; cmd_api "$@" ;;
  shell) shift; cmd_shell "$@" ;;
  desktop) shift; cmd_desktop "$@" ;;
  *) sed -n '2,16p' "$0"; exit 2 ;;
esac
