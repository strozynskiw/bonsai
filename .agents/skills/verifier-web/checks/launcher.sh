#!/usr/bin/env bash
# Exercise the launcher without replacing the developer's current verification run.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
repo="$(cd "$here/../../.." && pwd)"
binary="${BONSAI_BIN:-$repo/target/debug/bonsai}"
[[ "$binary" == /* ]] || binary="$PWD/$binary"
[[ -x "$binary" ]] || { echo "Run cargo build --locked first" >&2; exit 2; }

# Include spaces and a quote to exercise both the opener and database setup.
scratch="$(mktemp -d "$repo/target/web launcher's test-XXXXXXXX")"
skill="$scratch/.agents/skills/verifier-web"
driver="$skill/web.sh"
current="$scratch/target/web-verification/current"
cleanup() {
  if [[ -L "$current" ]]; then "$driver" stop >/dev/null; fi
  rm -rf "$scratch"
}
trap cleanup EXIT
mkdir -p "$skill" "$scratch/target/debug"
cp "$here"/{web.sh,mock_model.py} "$skill/"
# A failing binary exercises cleanup after the mock has already started.
printf '#!/bin/sh\nexit 1\n' > "$scratch/target/debug/bonsai"
chmod +x "$scratch/target/debug/bonsai"

if "$driver" start --no-build --agents 9 >/dev/null 2>&1; then
  echo "Launcher accepted an invalid agent count" >&2
  exit 1
fi
[[ ! -L "$current" ]]
if "$driver" start --no-build >"$scratch/failure.log" 2>&1; then
  echo "Launcher hid a startup failure" >&2
  exit 1
fi
grep -q 'bonsai web exited' "$scratch/failure.log"
[[ -L "$current" && ! -e "$current/web.pid" && ! -e "$current/mock.pid" ]]
ln -sf "$binary" "$scratch/target/debug/bonsai"
"$driver" start --no-build >/dev/null
"$driver" api GET /sessions >/dev/null
if "$driver" api GET /does-not-exist >/dev/null 2>&1; then
  echo "Launcher hid an HTTP error" >&2
  exit 1
fi
[[ -z "$(find "$current/tmp" -name 'auth.*')" ]]
# Check variables in the child shell, after the launcher resets its environment.
# shellcheck disable=SC2016
OUTSIDE_TEST=sentinel "$driver" shell sh -ec '
  test -z "$OUTSIDE_TEST"
  test "$HOME" = "$(dirname "$BONSAI_HOME")/home"
  # A sibling HOME cannot stop instruction discovery above a trusted repo.
  test "$(pwd -P)" = "$HOME/project"
  test -f calc.py
'
"$driver" restart >/dev/null
"$driver" api GET /sessions >/dev/null
"$driver" stop >/dev/null
[[ ! -e "$current/web.pid" && ! -e "$current/mock.pid" ]]
echo "ok   isolated web launcher"
