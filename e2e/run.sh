#!/usr/bin/env bash
# Local e2e runner for the bonsai TUI.
#
#   ./e2e/run.sh                         # build once, run every case, summarize
#   ./e2e/run.sh cases/01_execution_modes.sh   # run a single case
#
# Builds the debug binary, then runs each scenario in its own isolated tmux +
# BONSAI_HOME. Exits non-zero if any case fails (CI / pre-push friendly).
set -uo pipefail
cd "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"   # the e2e/ directory
ROOT="$(cd .. && pwd)"
# shellcheck source=e2e/lock.sh
. "$(dirname "${BASH_SOURCE[0]}")/lock.sh"
E2E_RUN_EVIDENCE_ROOT="$ROOT/target/tui-verification/e2e/$(date -u +%Y%m%dT%H%M%SZ)-$$"
export E2E_RUN_EVIDENCE_ROOT
mkdir -p "$E2E_RUN_EVIDENCE_ROOT"
touch "$E2E_RUN_EVIDENCE_ROOT/.active"

finalize_evidence() {
  local retained=0 run lock
  touch "$E2E_RUN_EVIDENCE_ROOT/.completed"
  rm -f "$E2E_RUN_EVIDENCE_ROOT/.active"
  while IFS= read -r run; do
    [[ "$run" != *.verifier-retention-lock ]] || continue
    lock="${run}.verifier-retention-lock"
    claim_lock "$lock" || continue
    if [[ ! -e "$run/.active" && -f "$run/.completed" ]]; then
      retained=$((retained + 1))
      [[ "$retained" -le 20 ]] || rm -rf "$run"
    fi
    release_lock "$lock"
  done < <(find "$(dirname "$E2E_RUN_EVIDENCE_ROOT")" -mindepth 1 -maxdepth 1 -type d -print | sort -r)
}
trap finalize_evidence EXIT

if ! command -v tmux >/dev/null 2>&1 && [ ! -x /opt/homebrew/bin/tmux ]; then
  echo "error: tmux not found. Install it with: brew install tmux" >&2
  exit 2
fi

echo "building debug binary…"
( cd "$ROOT" && cargo build ) || { echo "FAIL: build failed"; exit 1; }

if [ "$#" -ge 1 ]; then
  cases=("$@")
else
  cases=()
  for c in cases/*.sh; do cases+=("$c"); done
fi

pass=0; fail=0; failed=()
if bash tests/verifier_isolation.sh; then
  pass=$((pass + 1))
else
  fail=$((fail + 1)); failed+=("verifier_isolation.sh")
fi
for c in "${cases[@]}"; do
  if bash "$c"; then
    pass=$((pass + 1))
  else
    fail=$((fail + 1)); failed+=("$(basename "$c")")
  fi
done

echo
echo "================================================"
echo "e2e summary: $pass passed, $fail failed"
echo "evidence: $E2E_RUN_EVIDENCE_ROOT"
[ "$fail" -gt 0 ] && printf '  failed: %s\n' "${failed[*]}"
exit "$fail"
