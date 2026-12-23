#!/usr/bin/env bash
# Drive retry-missing-runners.sh against a fake `gh` that replays attempts.
set -euo pipefail

script=$(cd "$(dirname "$0")" && pwd)/retry-missing-runners.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
cat > "$work/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
attempt=$(<"$FAKE/attempt")
[[ "$1" == api ]] || exit 2
if [[ "$2" == --method ]]; then
  [[ "$3 $4" == "POST repos/o/r/actions/runs/7/rerun-failed-jobs" ]] || exit 2
  echo restart >> "$FAKE/restarts"
  echo pending > "$FAKE/pending"
  exit 0
fi
[[ "$3" == --jq ]] || exit 2
case "$2" in
  repos/o/r/actions/runs/7)
    # The old attempt stays visible once, then the new one is queued once.
    status=completed
    if [[ -e "$FAKE/pending" ]]; then
      if [[ $(<"$FAKE/pending") == pending ]]; then
        echo queued > "$FAKE/pending"
      else
        rm "$FAKE/pending"
        attempt=$((attempt + 1))
        echo "$attempt" > "$FAKE/attempt"
        status=queued
      fi
    fi
    jq -n --arg s "$status" --argjson a "$attempt" \
      --arg c "$(jq -r .conclusion "$FAKE/$attempt.json")" \
      '{status: $s, conclusion: (if $s == "completed" then $c else null end), run_attempt: $a}' \
      | jq -r "$4"
    ;;
  "repos/o/r/actions/runs/7/jobs?per_page=100") jq -r "$4" "$FAKE/$attempt.json" ;;
  *) exit 2 ;;
esac
GH
chmod +x "$work/bin/gh"

ok='{"conclusion":"success","runner_id":1,"steps":[{}]}'
skipped='{"conclusion":"skipped","runner_id":0,"steps":[]}'
missing='{"conclusion":"cancelled","runner_id":0,"steps":[]}'
failed='{"conclusion":"failure","runner_id":1,"steps":[{}]}'
stopped='{"conclusion":"cancelled","runner_id":1,"steps":[{}]}'

# check NAME EXPECTED_RESTARTS EXPECTED_OUTPUT "CONCLUSION JOB..." per attempt
check() {
  local name=$1 restarts=$2 output=$3 n=0 attempt conclusion jobs actual
  shift 3
  export FAKE="$work/$name"
  mkdir "$FAKE"
  echo 1 > "$FAKE/attempt"
  : > "$FAKE/restarts"
  for attempt in "$@"; do
    n=$((n + 1))
    conclusion=${attempt%% *}
    jobs=${attempt#* }
    jq -n --arg c "$conclusion" --argjson j "[${jobs// /,}]" \
      '{conclusion: $c, jobs: $j}' > "$FAKE/$n.json"
  done
  actual=$(PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r RETRY_INTERVAL=0 bash "$script" 7)
  if [[ $(wc -l < "$FAKE/restarts") -ne $restarts || "$actual" != *"$output"* ]]; then
    echo "FAIL $name: expected $restarts restarts and '$output', got: $actual" >&2
    exit 1
  fi
  echo "ok   $name"
}

check recovers 1 "Attempt 2 ended with: success" \
  "failure $ok $missing $skipped" "success $ok $ok $ok"
check recovers-late 2 "Attempt 3 ended with: success" \
  "failure $ok $missing" "failure $ok $missing" "success $ok $ok"
check real-failure 0 "real failure" "failure $ok $failed"
check mixed-failure 0 "real failure" "failure $failed $missing"
check failure-after-restart 1 "Attempt 2 has a real failure" \
  "failure $ok $missing" "failure $ok $failed"
check stopped-while-running 0 "real failure" "failure $ok $stopped"
check cancelled-run 0 "ended with: cancelled" "cancelled $ok $missing"
check gives-up 3 "::warning::GitHub had no runner in 4 attempts" \
  "failure $missing" "failure $missing" "failure $missing" "failure $missing"
