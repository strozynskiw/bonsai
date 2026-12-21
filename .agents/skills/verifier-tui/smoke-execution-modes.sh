#!/usr/bin/env bash
# Use the maintained, isolated test case for the execution-mode smoke check.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
if [[ -z "${BONSAI_BIN:-}" ]]; then
  cargo build --locked --manifest-path "$ROOT/Cargo.toml"
elif [[ "$BONSAI_BIN" != /* ]]; then
  export BONSAI_BIN="$PWD/$BONSAI_BIN"
fi
cd "$ROOT"
exec bash e2e/cases/01_execution_modes.sh
