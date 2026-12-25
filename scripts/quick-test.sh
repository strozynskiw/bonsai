#!/usr/bin/env bash
# Unit tests with a fast rebuild after each edit, for local work.
#   scripts/quick-test.sh                      run all unit tests
#   scripts/quick-test.sh FILTER [-- ARGS]     run the matching ones
# `cargo test --locked` stays the check before a commit: it also runs the
# integration tests, and it is what CI runs.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
# Unoptimized async code keeps large values on the stack, which outgrows the
# 2 MiB a test thread gets.
export RUST_MIN_STACK="${RUST_MIN_STACK:-16777216}"
exec cargo test --locked --profile quick --bin bonsai "$@"
