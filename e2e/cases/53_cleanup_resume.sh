#!/usr/bin/env bash
# Automatic cleanup must not delete the old session that is being opened.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "53_cleanup_resume: opening an old session keeps it"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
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

for n in 1 2; do
  if [ "$n" = 1 ]; then
    # Finish setup so it won't defer release notes on later launches.
    tui_start 120 32 "Choose what this project may do" keep || e2e_done
    tui_keys Enter
    expect_meta "workspace configured" "Coding ·"
  else
    tui_start 120 32 || e2e_done
  fi
  tui_keys "/model openai-compatible:mock-model" Enter
  expect_meta "mock provider" "Coding · mock-model"
  tui_keys "Task number $n" Enter
  expect "answer $n" "Model reply $n."
  tui_quit || e2e_done
done

database="$E2E_BONSAI_HOME/bonsai.db"
python3 - "$database" <<'PY' || _fail "could not age the sessions"
import sqlite3, sys, time
with sqlite3.connect(sys.argv[1]) as db:
    old = int((time.time() - 20 * 86400) * 1000)
    db.execute("UPDATE sessions SET status = 'completed', updated_at_ms = ?", (old,))
    # The first launch after an update may resume a session directly.
    seen = db.execute("UPDATE user_preferences SET value = '0.0.0' WHERE key = 'release_notes_seen'")
    assert seen.rowcount == 1
    columns = [row[1] for row in db.execute("PRAGMA table_info(user_preferences)")]
    values = {"key": "history_cleanup", "value": "14 days"}
    row = [values.get(name, old) for name in columns]
    db.execute(f"INSERT INTO user_preferences VALUES ({','.join('?' * len(row))})", row)
PY
session_ids() {
  python3 -c "import sqlite3, sys; print(*[r[0] for r in sqlite3.connect(sys.argv[1]).execute(\"SELECT id FROM sessions WHERE kind = 'task' ORDER BY id\")])" "$database"
}
[ "$(session_ids)" = "1 2" ] && _pass "two old sessions" || _fail "unexpected sessions: $(session_ids)"

E2E_BONSAI_ARGS=(--continue 1)
tui_start 120 32 "(Coding|Planning) ·|What's new" || e2e_done
expect "release notes survive session restoration" "What's new"
tui_keys Escape
expect "the old session opens" "Model reply 1."
for _ in {1..60}; do [ "$(session_ids)" = "1" ] && break; sleep 0.15; done
[ "$(session_ids)" = "1" ] && _pass "only the other old session is removed" || _fail "sessions left: $(session_ids)"
tui_quit
tui_start 120 32 || e2e_done
expect "the same session reopens" "Model reply 1."
forbid "release notes show only once" "What's new"
tui_quit
e2e_done
