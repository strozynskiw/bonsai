#!/usr/bin/env bash
# Exclusive lock primitives shared by the e2e harness.
#
# A lock directory never decides ownership by mkdir's exit status. Ubuntu 26.04
# ships uutils coreutils, whose mkdir reports success to every contender racing
# an absent path, so two harnesses can both "acquire" one root and then delete
# each other's lock. Ownership is claimed instead with an O_EXCL owner file,
# which the kernel guarantees only one contender can create; the directory stays
# as the lock marker callers and tests already look for.

# claim_lock PATH: claim PATH once. Succeeds only for the single owner. A stale
# empty lock directory (older harness, interrupted run) stays claimable, while a
# directory whose owner file survived a crash keeps failing closed.
claim_lock() {
  local lock="$1"
  mkdir "$lock" 2>/dev/null || [[ -d "$lock" ]] || return 1
  ( set -o noclobber; printf '%s\n' "$$" > "$lock/owner" ) 2>/dev/null || return 1
  return 0
}

# release_lock PATH: release a lock this process owns. Idempotent, and never
# steals a lock another process has since claimed.
release_lock() {
  local lock="$1"
  if [[ "$(cat "$lock/owner" 2>/dev/null)" == "$$" ]]; then
    rm -f "$lock/owner"
  fi
  rmdir "$lock" 2>/dev/null || true
}

# wait_lock PATH [ATTEMPTS]: block until claim_lock succeeds.
# Returns 0 when owned, 2 when the path is a symlink or not a directory (fail
# closed), 3 when the lock stays busy for ATTEMPTS deciseconds.
wait_lock() {
  local lock="$1" attempts="${2:-300}" taken=0
  until claim_lock "$lock"; do
    if [[ -L "$lock" ]] || { [[ -e "$lock" ]] && [[ ! -d "$lock" ]]; }; then
      return 2
    fi
    taken=$((taken + 1))
    (( taken < attempts )) || return 3
    sleep 0.1
  done
  return 0
}
