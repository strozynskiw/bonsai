#!/usr/bin/env bash
# Resume delivery evidence without turning unsent follow-ups into model input.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
e2e_begin "39_followup_delivery: saved labels and no implicit resend"
provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_completion_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "mock provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
tui_start 140 40 || e2e_done
tui_keys "/model" Enter
expect "model picker opens" "Filter models:"
tui_keys Left End Right
tui_keys "mock-model"
expect "mock model is filtered" "OpenAI Compatible · mock-model"
tui_keys Enter
expect_meta "isolated model selected" "Coding · mock-model"
tui_keys "Seed delivery history" Enter
expect "seed reply appears" "deterministic request-1 complete"
# The reply can render before the turn settles. A busy /quit opens a prompt.
expect_meta "seed turn returns to idle" "● Coding · mock-model"
tui_quit || e2e_done

target_id="$(python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY'
import json
import sqlite3
import sys
with sqlite3.connect(sys.argv[1]) as db:
    session = db.execute('SELECT MAX(id) FROM sessions').fetchone()[0]
    seq = db.execute('SELECT COALESCE(MAX(seq),-1)+1 FROM transcript_blocks WHERE session_id=?',(session,)).fetchone()[0]
    for offset, (state, text) in enumerate([
        ('delivered','Previously received follow-up'),
        ('interrupted','Unsent follow-up sentinel'),
        ('unknown','Unknown delivery sentinel'),
    ]):
        metadata = json.dumps({'run_id':'recorded-run','request_id':state,'state':state})
        db.execute("INSERT INTO transcript_blocks(session_id,seq,kind,title,body,metadata_json) VALUES (?,?,'followup','',?,?)",(session,seq+offset,text,metadata))
    print(session)
PY
)"
[ -n "$target_id" ] || { _fail "missing seeded session"; e2e_done; }
E2E_BONSAI_ARGS=(-c "$target_id")
tui_start 140 40 || e2e_done
expect "received follow-up keeps its label" "you · Delivered"
expect "unsent follow-up stays visible" "Not delivered (run ended)"
expect "uncertain receipt stays explicit" "Delivery unknown (run interrupted)"
tui_keys "Continue the saved conversation" Enter
expect "new explicit reply appears" "deterministic request-2 complete"
expect_meta "resumed turn returns to idle" "● Coding · mock-model"
tui_quit || e2e_done
if python3 - "$provider_requests" <<'PY'
import json
import sys
with open(sys.argv[1],encoding='utf-8') as stream:
    requests = [json.loads(line) for line in stream if line.strip()]
assert len(requests) == 2, 'resume must not automatically prompt'
payload = json.dumps(requests[-1].get('messages',[]))
assert 'Unsent follow-up sentinel' not in payload
assert 'Unknown delivery sentinel' not in payload
PY
then
  _pass "historical unsent input is not replayed"
else
  _fail "historical unsent input reached the model"
fi
e2e_done
