#!/usr/bin/env bash
# Exercise the real suite driver without starting a compiler, tmux or Bonsai.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
mkdir -p "$work"/{bin,scripts,e2e/{tests,cases}}
mkdir "$work/e2e/probe"
cp e2e/cases/{22_compound_permissions,54_prompt_while_typing}.sh "$work/e2e/probe/"
cp e2e/{run,lock,verifier,lib}.sh "$work/e2e/"
cp scripts/quick-test.sh "$work/scripts/"
cd "$work"
export work PATH="$work/bin:$PATH"
cat > bin/tmux <<'TMUX'
#!/usr/bin/env bash
set -eu
echo "$3" >> tmux.calls
[[ "$1" == -S && "$2" == "$E2E_HOME/"* ]] || touch unsafe-socket
if [[ "$3" == new-session && "$phase" == launch ]]; then
  echo "server exited unexpectedly" >&2
  exit 42
fi
TMUX
export HOME="$work/parent" BONSAI_HOME="$work/parent-state"
mkdir "$HOME" "$BONSAI_HOME"
echo sentinel > "$BONSAI_HOME/bonsai.db"
cat > 'bin/current bonsai' <<'PROBE'
#!/usr/bin/env bash
set -eu
test "$HOME" = "$1/home"
test "$BONSAI_HOME" = "$1/bonsai"
test "$XDG_CONFIG_HOME" = "$1/xdg/config"
test "$BONSAI_DISABLE_KEYRING" = 1
echo child > "$BONSAI_HOME/bonsai.db"
PROBE
cat > bin/cargo <<'CARGO'
#!/usr/bin/env bash
echo "$*" >> "$work/cargo.log"
[[ "$1" == test ]] || exit 0
python3 -I - <<'PY'
import json, os
binary = os.environ["work"] + "/bin/current bonsai"
if os.getenv("BROKEN"):
    binary += "-missing"
for test in (False, True):
    if not test and os.getenv('MISSING'):
        continue
    row = dict(manifest_path=os.environ["work"] + "/Cargo.toml", reason='compiler-artifact', target=dict(name='bonsai', kind=['bin']),
        profile=dict(test=test), executable=binary if not test else '/wrong')
    print(json.dumps(row))
    if not test and os.getenv('AMBIGUOUS'):
        print(json.dumps(dict(row, executable="/wrong")))
PY
[[ -z "${BUILD_FAIL:-}" ]]
CARGO
chmod +x bin/*
cat > e2e/tests/verifier_isolation.sh <<'CASE'
echo isolation >> "$work/events"
CASE
cat > e2e/cases/first.sh <<'CASE'
set -eu
test "$BONSAI_BIN" = "$work/bin/current bonsai"
test -e "$E2E_RUN_EVIDENCE_ROOT/.active"
echo "$E2E_RUN_EVIDENCE_ROOT" > "$work/first"
for _ in {1..100}; do test ! -f "$work/second" || break; sleep .03; done
test -f "$work/second"
./verifier.sh --allow-reusable-roots --binary "$BONSAI_BIN" --state-root "$work/state" \
  --evidence-dir "$E2E_RUN_EVIDENCE_ROOT/probe" -- "$work/state"
echo first >> "$work/events"
CASE
cat > e2e/cases/second.sh <<'CASE'
echo "$E2E_RUN_EVIDENCE_ROOT" > "$work/second"
echo second >> "$work/events"
echo "deliberate case failure"
exit 5
CASE
cat > 'e2e/cases/third case.sh' <<'CASE'
echo third >> "$work/events"
CASE
status=0
./e2e/run.sh --quick --jobs 2 > output 2>&1 || status=$?
grep -qF 'e2e summary: 3 passed, 1 failed' output || { cat output; exit 1; }
test "$status" -eq 1
grep -q 'failed: second.sh' output
grep -q 'deliberate case failure' output
test "$(cat cargo.log)" = 'test --locked --profile quick --no-run --message-format=json-render-diagnostics'
test "$(sort events)" = "$(printf 'first\nisolation\nsecond\nthird')"
test "$(cat "$BONSAI_HOME/bonsai.db")" = sentinel
test "$(cat "$work/state/bonsai/bonsai.db")" = child
test "$(cat first)" != "$(cat second)"
for lane in first second; do
  test -f "$(cat "$lane")/.completed"
  test ! -e "$(cat "$lane")/.active"
done

# Even a previous executable on disk must not let cases start after a bad build.
: > events
for arg in BUILD_FAIL=1 MISSING=1 BROKEN=1 AMBIGUOUS=1; do
  if env "$arg" ./e2e/run.sh --quick >/dev/null 2>&1; then exit 1; fi
  test ! -s events
done
if ./e2e/run.sh --jobs 0 >/dev/null 2>&1; then exit 1; fi
test ! -s events

: > cargo.log
./e2e/run.sh 'cases/third case.sh' > output
grep -qF 'e2e summary: 2 passed, 0 failed' output
test "$(cat cargo.log)" = build

# A failed tmux launch must never poll a pane, retry, or masquerade as
# a successful launch whose chat screen did not render.
(
  source e2e/lib.sh
  E2E_RUN_EVIDENCE_ROOT="$work/launches"
  e2e_begin "tmux launch"
  export E2E_HOME phase
  wait_for() { echo poll >> tmux.calls; [[ "$phase" == ready ]]; }

  phase=launch
  if tui_start > launch.log 2>&1; then exit 1; fi
  if [[ "$(cat tmux.calls)" != new-session ]]; then
    cat launch.log tmux.calls
    exit 1
  fi
  test "$E2E_FAIL" -eq 1
  grep -qF 'tmux new-session failed (exit 42)' launch.log
  grep -qF 'server exited unexpectedly' launch.log
  grep -qF 'server exited unexpectedly' "$E2E_EVIDENCE/launches/0001/tmux.log"

  phase=waiting
  if tui_start > startup.log 2>&1; then exit 1; fi
  test "$E2E_FAIL" -eq 2
  grep -qF 'never rendered' startup.log
  previous="$E2E_SOCK"
  phase=ready
  tui_start
  test "$E2E_SOCK" != "$previous"
  test ! -e unsafe-socket
)

# A busy launch can reach onboarding only in the second startup window.
# Advance the fake pane by poll count, including a delayed redraw after Escape.
(
  source e2e/lib.sh
  E2E_RUN_EVIDENCE_ROOT="$work/startup"
  E2E_STARTUP_WAIT=1
  e2e_begin "late onboarding"
  sleep() { ticks=$((ticks + 1)); }
  tx() {
    case "$1" in
      new-session|kill-server) ;;
      capture-pane)
        if (( ticks < 7 )); then return 0; fi
        if [[ "$screen" == chat ]] || [[ "$screen" == late && "$sent" == Escape && "$ticks" -ge 9 ]]; then
          echo "Coding · mock-model"
        else
          echo "Welcome to Bonsai"
        fi ;;
      send-keys) sent+="$4" ;;
      *) exit 1 ;;
    esac
  }
  ticks=0 sent='' screen=late
  tui_start
  [[ "$sent" == Escape && "$ticks" -ge 9 && "$ticks" -lt 14 ]]
  ticks=0 sent='' screen=welcome
  tui_start 120 34 "Welcome to Bonsai" keep
  [[ -z "$sent" ]]
  ticks=0 sent='' screen=chat
  tui_start
  [[ -z "$sent" ]]
  ticks=0 sent='' screen=stuck
  if tui_start > stuck.log 2>&1; then exit 1; fi
  [[ "$sent" == Escape && "$ticks" -eq 14 && "$E2E_FAIL" -eq 1 ]]
  grep -qF 'never rendered' stuck.log
)

# Run a real case against a terminal that has settled but is still shutting
# down. Only a second liveness check lets the simulated verifier release its
# locks. Screen captures and elapsed time cannot advance the handshake.
cat >> e2e/lib.sh <<'DRIVER'
source "$E2E_LIB_DIR/lock.sh"
python3() { echo 'http://127.0.0.1:9/v1' > "$2"; : > "$3"; }
tui_start() {
  E2E_LAUNCH_SEQUENCE=1
  E2E_SOCK="$E2E_HOME/mock"
  shard_lock="$E2E_RUN_EVIDENCE_ROOT.verifier-retention-lock"
  launch_lock="$E2E_EVIDENCE/launches/0001.verifier-lock"
  mkdir -p "$E2E_EVIDENCE/launches"
  claim_lock "$shard_lock" && claim_lock "$launch_lock" || exit 1
  printf '%s\n' "$launch_lock" > "$work/launch-lock"
  phase=running
}
tui_text() {
  echo "● Coding · mock-model $phase"
  echo 'Allow this command to run  echo COMPOUND_ALLOW_APPROVED'
  echo 'COMPOUND_BLOCKED_MARKER COMPOUND_ALLOW_DENIED'
}
tx() {
  case "$1:$phase" in
    send-keys:running) [[ "$4" != /quit ]] || phase=quitting ;;
    has-session:quitting) phase=finalizing ;;
    has-session:finalizing)
      release_lock "$launch_lock"
      release_lock "$shard_lock"
      phase=exited
      return 1 ;;
    has-session:exited) return 1 ;;
    kill-server:exited) ;;
    kill-server:*) touch "$work/killed-early" ;;
  esac
}
DRIVER
E2E_SETTLE_TRIES=3 E2E_RUN_EVIDENCE_ROOT="$work/shard" \
  bash e2e/probe/22_compound_permissions.sh >quit.log || { cat quit.log; exit 1; }
if [[ -f killed-early || -e shard.verifier-retention-lock || -e "$(cat launch-lock)" ]]; then
  echo "case cleaned up before verifier shutdown released its locks" >&2
  exit 1
fi
# Exercise the typing case without a provider, wall-clock delays or tmux.
# No later key, especially /quit, belongs in an unconfirmed pane.
cat >> e2e/lib.sh <<'DRIVER'
e2e_begin() {
  E2E_NAME="$1"
  E2E_HOME="$work/typing-$probe"
  E2E_EVIDENCE="$E2E_HOME"
  mkdir "$E2E_HOME"
  echo mock > "$E2E_HOME/provider-url"
  echo first > "$E2E_HOME/provider-requests.jsonl"
  if [[ "$probe" == answered ]]; then echo second >> "$E2E_HOME/provider-requests.jsonl"; fi
}
python3() { :; }
sleep() { :; }
tui_start() { phase=start draft='' E2E_ASSERT_TRIES=2; }
tui_text() {
  [[ "$probe" == model ]] || echo "● Coding · mock-model · ask"
  case "$phase:$probe" in
    first:missing|second:missing-second|done:missing-result) ;;
    first:*) echo "Allow this command to run? echo COMPOUND_ALLOW_APPROVED" ;;
    second:marker) echo "TYPING_MARKER" ;;
    second:*) echo "Allow this command to run? TYPING_MARKER" ;;
    done:*) echo "COMPOUND_ALLOW_DENIED" ;;
  esac
  if [[ "$phase:$probe" == done:lost ]]; then return 0; fi
  echo "│  > ${draft:-Ask the agent to inspect, edit, test, or explain...} │"
}
tx() {
  [[ "$1" != has-session ]] || return 1
  [[ "$1" == send-keys ]] || exit 1
  case "$4" in
    -l) draft+="$6"; return ;;
    /model*) phase=model ;;
    /autonomy*) phase=ask ;;
    Run*) phase=first ;;
    d) if [[ "$phase" == first ]]; then phase=second; else phase=done; fi ;;
    C-u) phase=clear; if [[ "$probe" != uncleared ]]; then draft=; fi ;;
    /quit) phase=quit ;;
    *) exit 1 ;;
  esac
  echo "$phase" >> "$E2E_HOME/keys"
}
DRIVER
for probe in missing answered missing-second marker missing-result lost uncleared model success; do
  status=0
  probe="$probe" E2E_SETTLE_TRIES=0 bash e2e/probe/54_prompt_while_typing.sh >typing.log || status=$?
  expected=1
  case "$probe" in
    model) keys=model ;;
    missing|answered) keys="model ask first" ;;
    missing-second|marker) keys="model ask first second" ;;
    missing-result|lost) keys="model ask first second done" ;;
    uncleared) keys="model ask first second done clear" ;;
    success) keys="model ask first second done clear quit"; expected=0 ;;
  esac
  if [[ "$status" != "$expected" || "$(paste -s -d ' ' "typing-$probe/keys")" != "$keys" ]]; then
    cat typing.log "typing-$probe/keys"
    exit 1
  fi
done
echo "PASS: suite runner"
