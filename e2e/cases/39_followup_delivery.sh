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
    for offset, (state, text, recovery) in enumerate([
        ('delivered','Previously received follow-up',None),
        ('interrupted','Explain [Text 1: 4 lines] please','text'),
        ('interrupted','[Text 2: 8 lines]','requires_attachments'),
        ('interrupted','Unsent follow-up sentinel',None),
        ('unknown','Unknown delivery sentinel',None),
    ]):
        receipt = {'run_id':'recorded-run','request_id':str(offset),'state':state}
        if recovery:
            receipt.update(run_id='tui-recorded', recovery=recovery)
        metadata = json.dumps(receipt)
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
tui_keys F3
expect_input "explicit recovery restores only confirmed unsent text" "Unsent follow-up sentinel"
tui_keys Escape
tui_keys "Continue the saved conversation" Enter
expect "new explicit reply appears" "deterministic request-2 complete"
expect_meta "resumed turn returns to idle" "● Coding · mock-model"
tui_keys F3
expect_input "cancelling the draft keeps recovery available" "Unsent follow-up sentinel"
tui_keys Enter
expect "explicit resend gets a reply" "deterministic request-3 complete"
expect "original interruption remains visible" "Not delivered in original run · resent"
expect_meta "resend settles" "● Coding · mock-model"
tui_quit || e2e_done
tui_start 140 40 || e2e_done
expect "resend receipt survives restart" "Not delivered in original run · resent"
tui_keys F3
expect_input "F3 restores the earlier literal text" "Explain [Text 1: 4 lines] please"
expect "missing payload does not block the earlier message" "Skipped 1 unavailable"
forbid "farewell is transient" "Goodbye!"
tui_keys Enter
expect "earlier resend gets a reply" "deterministic request-4 complete"
expect_meta "second resend settles" "● Coding · mock-model"
tui_keys F3
expect "only the unavailable attachment remains" "Attachments unavailable"
forbid_input "F3 skips confirmed resends" "Explain [Text 1: 4 lines] please"
tui_quit || e2e_done
if python3 - "$provider_requests" <<'PY'
import json
import sys
with open(sys.argv[1],encoding='utf-8') as stream:
    requests = [json.loads(line) for line in stream if line.strip()]
assert len(requests) == 4, 'resume must not automatically prompt'
# The provider can receive recalled memory after the submitted message.
for number, expected in [(3, "Unsent follow-up sentinel"), (4, "Explain [Text 1: 4 lines] please")]:
    inputs = [m["content"] for m in requests[number - 1]["messages"] if m["role"] == "user"]
    assert inputs.count(expected) == 1, f"request {number} should contain one explicit resend"
assert "Explain [Text 1: 4 lines] please" not in json.dumps(requests[:3])
assert "[Text 2: 8 lines]" not in json.dumps(requests)
payload = json.dumps(requests[1].get('messages',[]))
assert 'Unsent follow-up sentinel' not in payload
assert 'Unknown delivery sentinel' not in payload
PY
then
  _pass "historical unsent input is not replayed"
else
  _fail "historical unsent input reached the model"
fi
e2e_done
