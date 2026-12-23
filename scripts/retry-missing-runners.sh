#!/usr/bin/env bash
# Restart a workflow run that failed only because GitHub had no hosted runner.
# A run with any real failure is left alone.
# Usage: GITHUB_REPOSITORY=owner/repo retry-missing-runners.sh RUN_ID
set -euo pipefail

run="repos/${GITHUB_REPOSITORY:?}/actions/runs/${1:?run id}"
max_attempts=4
interval=${RETRY_INTERVAL:-60}
restarted=0

while :; do
  state=$(gh api "$run" --jq '"\(.status) \(.conclusion) \(.run_attempt)"')
  read -r status conclusion attempt <<<"$state"
  # A restart takes a moment to show up as a new attempt.
  if [[ "$status" != completed || "$attempt" == "$restarted" ]]; then
    sleep "$interval"
    continue
  fi
  if [[ "$conclusion" != failure ]]; then
    echo "Attempt $attempt ended with: $conclusion"
    exit 0
  fi

  # A job that never got a runner is cancelled without a runner or any step.
  cause=$(gh api "$run/jobs?per_page=100" --jq '
    [.jobs[] | select(.conclusion != "success" and .conclusion != "skipped")]
    | if length > 0 and all(.[];
        .conclusion == "cancelled" and (.runner_id // 0) == 0 and (.steps | length) == 0)
      then "runner" else "job" end')
  if [[ "$cause" != runner ]]; then
    echo "Attempt $attempt has a real failure; not restarting it."
    exit 0
  fi
  if ((attempt >= max_attempts)); then
    echo "::warning::GitHub had no runner in $attempt attempts; giving up."
    exit 0
  fi

  echo "Attempt $attempt got no runner; restarting the missing jobs."
  gh api --method POST "$run/rerun-failed-jobs" --silent
  restarted=$attempt
done
