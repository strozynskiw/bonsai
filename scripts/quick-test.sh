#!/usr/bin/env bash
# Tests with a fast rebuild after each edit, for local work.
#   scripts/quick-test.sh                      run all unit tests
#   scripts/quick-test.sh FILTER [-- ARGS]     run the matching ones
#   scripts/quick-test.sh --all                add the integration tests
# CI runs the same tests with the normal settings: `cargo test --locked`.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
# Unoptimized async code keeps large values on the stack, which outgrows the
# 2 MiB a test thread gets.
export RUST_MIN_STACK="${RUST_MIN_STACK:-16777216}"
targets=(--bin bonsai)
if [[ "${1:-}" == --all ]]; then
  targets=()
  shift
fi
exec cargo test --locked --profile quick ${targets[@]+"${targets[@]}"} "$@"
