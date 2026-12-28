#!/usr/bin/env bash
# Exercise the real suite driver without starting a compiler, tmux or Bonsai.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
mkdir -p "$work"/{bin,scripts,e2e/{tests,cases}}
cp e2e/{run,lock,verifier}.sh "$work/e2e/"
cp scripts/quick-test.sh "$work/scripts/"
cd "$work"
export work PATH="$work/bin:$PATH"
touch bin/tmux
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
echo "PASS: suite runner"
