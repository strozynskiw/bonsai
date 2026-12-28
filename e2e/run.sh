#!/usr/bin/env bash
# Local e2e runner for the bonsai TUI.
#
#   ./e2e/run.sh                         # build once, run every case, summarize
#   ./e2e/run.sh cases/01_execution_modes.sh   # run a single case
#   ./e2e/run.sh --quick --jobs 3        # reuse the quick test build
#
# Builds once, then runs each scenario in its own isolated tmux +
# BONSAI_HOME. Exits non-zero if any case fails (CI / pre-push friendly).
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 1   # the e2e/ directory
ROOT="$(cd .. && pwd)"
# shellcheck source=e2e/lock.sh
. "$ROOT/e2e/lock.sh"
quick=false
jobs=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --quick) quick=true; shift ;;
    --jobs)
      if [[ ! ${2:-} =~ ^[1-8]$ ]]; then
        echo 'error: --jobs needs a number from 1 to 8' >&2
        exit 2
      fi
      jobs=$2
      shift 2 ;;
    --) shift; break ;;
    -*) echo "error: unknown option $1" >&2; exit 2 ;;
    *) break ;;
  esac
done

finalize_evidence() {
  local retained=0 run lock
  for run in "${roots[@]}"; do
    touch "$run/.completed"
    rm -f "$run/.active"
  done
  while IFS= read -r run; do
    [[ "$run" != *.verifier-retention-lock ]] || continue
    lock="${run}.verifier-retention-lock"
    claim_lock "$lock" || continue
    if [[ ! -e "$run/.active" && -f "$run/.completed" ]]; then
      retained=$((retained + 1))
      [[ "$retained" -le 20 ]] || rm -rf "$run"
    fi
    release_lock "$lock"
  done < <(find "$evidence" -mindepth 1 -maxdepth 1 -type d -print | sort -r)
}

if ! command -v tmux >/dev/null 2>&1 && [ ! -x /opt/homebrew/bin/tmux ]; then
  echo "error: tmux not found. Install it with: brew install tmux" >&2
  exit 2
fi

if [[ "$quick" == true ]]; then
  echo "checking the quick test binary…"
  # Use Cargo's actual integration-test CLI, including dev features and
  # custom target directories. Never guess a path or accept a stale build.
  BONSAI_BIN=$("$ROOT/scripts/quick-test.sh" --all --no-run --message-format=json-render-diagnostics |
    python3 -I -c '
import json, os, sys
manifest = os.path.realpath(sys.argv[1])
bins = {m["executable"] for m in map(json.loads, sys.stdin)
        if m["reason"] == "compiler-artifact" and m["target"]["name"] == "bonsai"
        and m["target"]["kind"] == ["bin"] and m["profile"]["test"] is False
        and os.path.realpath(m["manifest_path"]) == manifest and m["executable"]}
if len(bins) != 1:
    sys.exit("expected one Bonsai executable from Cargo")
binary = bins.pop()
if not (os.path.isabs(binary) and os.path.isfile(binary) and os.access(binary, os.X_OK)):
    sys.exit("Cargo did not produce an executable")
print(binary)
' "$ROOT/Cargo.toml") || { echo "FAIL: quick build failed"; exit 1; }
  export BONSAI_BIN
else
  echo "building debug binary…"
  ( cd "$ROOT" && cargo build ) || { echo "FAIL: build failed"; exit 1; }
fi

if [ "$#" -ge 1 ]; then
  cases=("$@")
else
  cases=()
  for c in cases/*.sh; do cases+=("$c"); done
fi

# The verifier locks marked ancestors for the life of each launch. Give
# every worker its own active root so cases never queue on a shared lock.
evidence="$ROOT/target/tui-verification/e2e"
mkdir -p "$evidence" || exit 1
(( jobs <= ${#cases[@]} )) || jobs=${#cases[@]}
prefix="$evidence/$(date -u +%Y%m%dT%H%M%SZ)-$$"
roots=()
for ((i=0; i<jobs; i++)); do
  root="$prefix"
  (( jobs == 1 )) || root="$root-$i"
  mkdir "$root" && touch "$root/.active" || exit 1
  roots+=("$root")
done
export E2E_RUN_EVIDENCE_ROOT="${roots[0]}"

pass=0; fail=0; failed=()
if bash tests/verifier_isolation.sh; then
  pass=$((pass + 1))
else
  fail=$((fail + 1)); failed+=("verifier_isolation.sh")
fi
if (( jobs == 1 )); then
  for c in "${cases[@]}"; do
    if bash "$c"; then
      pass=$((pass + 1))
    else
      fail=$((fail + 1)); failed+=("$(basename "$c")")
    fi
  done
else
  # Portable to the system Bash on macOS, where wait -n is unavailable.
  worker() {
    local i root=${roots[$1]}
    export E2E_RUN_EVIDENCE_ROOT="$root"
    for ((i=$1; i<${#cases[@]}; i+=jobs)); do
      printf 'running %s\n' "${cases[i]}"
      if bash "${cases[i]}" > "$root/$i.log" 2>&1; then
        touch "$root/$i.passed" || return 1
      fi
    done
  }

  pids=()
  for ((i=0; i<jobs; i++)); do
    worker "$i" &
    pids+=("$!")
  done
  stopped=0
  for pid in "${pids[@]}"; do
    wait "$pid" || stopped=1
  done
  for ((i=0; i<${#cases[@]}; i++)); do
    root=${roots[i % jobs]}
    cat "$root/$i.log"
    if [[ -f "$root/$i.passed" ]]; then
      pass=$((pass + 1))
    else
      fail=$((fail + 1)); failed+=("$(basename "${cases[i]}")")
    fi
  done
  if (( stopped )); then
    echo "FAIL: suite worker terminated" >&2
    exit 1
  fi
fi
# Only joined workers can register their evidence for retention.
finalize_evidence

echo
echo "================================================"
echo "e2e summary: $pass passed, $fail failed"
printf 'evidence: %s\n' "${roots[@]}"
[ "$fail" -gt 0 ] && printf '  failed: %s\n' "${failed[*]}"
exit "$fail"
