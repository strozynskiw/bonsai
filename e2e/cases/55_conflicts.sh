#!/usr/bin/env bash
# /finish settles lines that the project and a worktree session both changed.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "55_conflicts: settle a conflict, by hand and by the agent"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
git init -q -b main
git config user.name Test
git config user.email test@example.invalid
printf 'one\ntwo\nthree\n' > notes.txt
printf 'one\nfrom the agent\nthree\n' > agent.txt
printf 'one\nboth agree\nthree\n' > settled.txt
git add .
git commit -qm start
requests="$E2E_EVIDENCE/requests.jsonl"
: > "$requests"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import sys
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT

ready, requests = map(Path, sys.argv[1:])
SCRIPT.clear()
SCRIPT.update({n: (f"Model reply {n}.", []) for n in range(1, 4)})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..100}; do
  [ -s "$ready" ] && break
  sleep 0.05
done
[ -s "$ready" ] || { _fail "provider startup"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$ready")"

tui_start 110 36 "Choose what this project may do" keep || e2e_done
tui_keys Enter
expect_meta "the project is trusted" "Coding ·"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "Plant an oak" Enter
expect "first answer" "Model reply 1."
tui_keys "/fork" Enter
expect "fork picker" "Fork from before a prompt"
tui_keys Enter
expect "the fork has its own worktree" "Fork of session #1."
tui_keys C-u
tui_keys "!cp agent.txt notes.txt && echo changed-here" Enter
expect "the fork changes a line" "changed-here"

printf 'one\nfrom the project\nthree\n' > notes.txt
git commit -qam "Change the same line"

tui_keys "/finish" Enter
expect "the conflict blocks the commit" "notes.txt changed on your branch"
expect "and can be settled here" "resolve conflicts"
tui_keys c
expect "nothing is decided yet" "0 of 1 decided"
expect "the project's version is shown" "from the project"
expect "the agent's version is shown" "from the agent"
expect "what both started from is shown" "Before"
tui_keys b
expect "a choice can be applied" "1 of 1 decided"
[ "$(<notes.txt)" = "$(printf 'one\nfrom the project\nthree')" ] \
  && _pass "choosing changes nothing" || _fail "the project changed"
tui_keys Enter
expect "the commit form comes back without a conflict" "commit + PR"
forbid "the conflict is gone" "changed on your branch"
tui_keys Escape
expect "the transcript says what happened" "The project's changes are in this session's files"
tui_keys "!cat notes.txt" Enter
expect "the fork holds the project's line" "from the project"

printf 'one\nthe project again\nthree\n' > notes.txt
git commit -qam "Change it once more"
tui_keys "/finish" Enter
expect "a new conflict is found" "notes.txt changed on your branch"
tui_keys c
expect "it is open" "0 of 1 decided"
tui_keys g
expect "the agent is asked" "Model reply 2."
if python3 - "$requests" <<'PY'
import json, sys
text = json.dumps(json.loads(open(sys.argv[1]).read().splitlines()[-1])["messages"])
assert "Settle the conflicts that are left" in text and "notes.txt" in text, text
PY
then _pass "the request names the file"
else _fail "the request is wrong"; fi
tui_keys "/finish" Enter
expect "markers keep it from being committed" "conflict markers"
tui_keys Escape
expect_gone "the form closes" "Save to"
tui_keys "!cp settled.txt notes.txt && echo settled-here" Enter
expect "the markers are gone" "settled-here"
tui_keys "/finish" Enter
expect "it can be committed" "commit + PR"
tui_keys Enter
expect "it is committed" "Committed"
branch="$(git for-each-ref --format='%(refname:short)' refs/heads | grep -v '^main$' | head -1)"
[ "$(git show "$branch:notes.txt" 2>/dev/null)" = "$(<settled.txt)" ] \
  && _pass "the branch has the settled lines" || _fail "wrong commit on '$branch'"
[ "$(git rev-parse "$branch^" 2>/dev/null)" = "$(git rev-parse main)" ] \
  && _pass "one commit on top of the project" || _fail "the commit has another parent"
[ -z "$(git status --porcelain)" ] && _pass "the project is untouched" || _fail "the project changed"
tui_quit
e2e_done
