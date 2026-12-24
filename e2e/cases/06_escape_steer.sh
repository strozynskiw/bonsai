#!/usr/bin/env bash
# Esc must only replace the foreground request after Enter queues a steer, and
# the interrupted request's delayed completion must not paint it as idle.
set -uo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
E2E_ASSERT_TRIES=80
WAIT=0.3
e2e_begin "06_escape_steer: replacement run keeps active spinner"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/requests.jsonl"
python3 "$E2E_LIB_DIR/mock_streaming_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
if [ ! -s "$provider_ready" ]; then
  _fail "mock provider did not start"
  e2e_done
fi
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"

tui_start 180 55 || e2e_done
tui_keys "/model" Enter
expect "model picker opens" "Filter models:"
tui_keys Left End Right
tui_keys "mock-model"
expect "mock model is filtered" "OpenAI Compatible · mock-model"
tui_keys Enter
expect_meta "mock model selected" "Coding · mock-model"

tui_keys "initial request" Enter
expect_meta "initial request is busy" "Coding · mock-model"
expect_meta "running hint advertises Enter queue" "Enter queue"
forbid_meta "running hint does not advertise Tab queue" "Tab queue"
forbid_meta "initial request has no idle dot" "● Coding"

tui_keys "unsent draft"
tui_keys Escape
forbid_input "Esc clears rather than sends an unqueued draft" "unsent draft"
forbid "unqueued Esc does not interrupt the request" "Run interrupted."
expect_meta "initial request remains busy after unqueued Esc" "Coding · mock-model"
forbid_meta "unqueued Esc keeps the active spinner" "● Coding"

tui_keys "first queued instruction" Enter
expect_meta "one message waiting" "Esc steer 1"
tui_keys "urgent steering" Enter
expect "Enter stages the steering message" "urgent steering"
expect_meta "explicit action and queue count" "Esc steer 2 · interrupt & send"
tui_keys "keep my private draft"
tui_keys Tab Tab Down
expect "sidebar can inspect the queue" "> Queued · 2"
forbid_meta "sidebar does not advertise steering" "Esc steer"
forbid_meta "sidebar Enter opens the selection" "Enter queue"
tui_keys Escape
expect_meta "leaving the sidebar keeps both messages queued" "Esc steer 2"
forbid "sidebar Escape keeps the request running" "Run interrupted."
expect_input "sidebar Escape preserves the draft" "keep my private draft"
tui_keys Tab Up
expect_meta "a focused row takes priority" "Esc clear"
tui_keys Escape
expect_meta "the first Esc clears the row and keeps the queue" "Esc steer"
forbid "clearing the row does not interrupt the request" "Run interrupted."
tui_keys Escape
expect "interrupted request finishes" "Run interrupted."
expect "steer is promoted into the transcript" "urgent steering"
forbid_input "Enter-cleared steer stays out of the composer" "urgent steering"
expect_meta "replacement request is busy" "Coding · mock-model"
forbid_meta "replacement request has no idle dot" "● Coding"

# Interrupt before the queue reaches the provider. Up must restore the
# original chip payload, even though its compact label looks identical.
expect "replacement provider stream started" "request-2 active"
expect_input "steering preserves a separate draft" "keep my private draft"
if python3 - "$provider_requests" <<'PYTEST'
import json, sys
requests = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8")]
assert len(requests) == 2, len(requests)
messages = [str(m["content"]) for m in requests[1]["messages"] if m["role"] == "user"]
text = "\n".join(messages)
assert text.count("urgent steering") == text.count("first queued instruction") == 1
assert text.index("first queued instruction") < text.index("urgent steering")
assert "keep my private draft" not in text
PYTEST
then _pass "both messages arrived exactly once in order"
else _fail "unexpected replacement request"; fi
tui_keys Escape
tx set-buffer $'line-one\nline-two\nline-three\nline-four\nline-five'
tx paste-buffer -pr -t "$E2E_SESSION"
expect_input "multiline paste is folded" "5 lines"
tui_keys F2
expect "paste preview opens" "Paste preview"
expect "paste preview preserves the fifth line" "line-five"
tui_keys Escape
expect_input "closing preview keeps the attachment" "5 lines"
tui_keys Enter
expect_meta "folded paste waits in the queue" "Esc steer"
tui_keys C-c
expect_meta "interrupted run is idle" "● Coding"
expect "unsent message offers recovery" "1 unsent · F3 to restore"
tui_keys Up
expect_input "history restores the folded paste" "5 lines"
tui_keys Enter
expect "recalled paste starts a fresh request" "request-3 active"
if python3 - "$provider_requests" <<'PYTEST'
import json, sys
requests = [json.loads(line) for line in open(sys.argv[1], encoding="utf-8")]
assert len(requests) == 3, len(requests)
# Recalled memory may follow the actual input as another user message.
payload = "<pasted-text-1>\nline-one\nline-two\nline-three\nline-four\nline-five\n</pasted-text-1>"
hits = [i for i, request in enumerate(requests, 1)
        for message in request["messages"]
        if message["role"] == "user" and message["content"] == payload]
assert hits == [3], hits
PYTEST
then _pass "recalled paste reaches the provider intact"
else _fail "missing original pasted payload"; fi

# A separate paste is interrupted and never sent. Its label may survive a
# restart, but payload bytes must never be copied into the saved conversation.
tx set-buffer $'private-unsent-a\nprivate-unsent-b\nprivate-unsent-c\nprivate-unsent-d'
tx paste-buffer -pr -t "$E2E_SESSION"
expect_input "second paste folded" "4 lines"
tui_keys Enter
expect_meta "second paste is queued" "Esc steer 1"
tui_keys C-c
expect_meta "second interruption settled" "● Coding"
expect "history delivery updates the original receipt" "Not delivered in original run · resent"
tui_keys F3 F2
expect "F3 restores the actual attachment" "private-unsent-d"
tui_keys Escape
tui_keys Escape
tui_quit || e2e_done
if python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PYTEST'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    stored = "\n".join(db.iterdump())
    assert "private-unsent-" not in stored
    label = db.execute("SELECT body FROM transcript_blocks WHERE kind='followup' ORDER BY seq DESC LIMIT 1").fetchone()
    assert label and "4 lines" in label[0], label
PYTEST
then _pass "only the undelivered attachment label was persisted"
else _fail "unexpected persistence of a cancelled paste"; fi
E2E_BONSAI_ARGS=(-c)
tui_start 180 55 || e2e_done
expect "undelivered paste on resume" "Not delivered (run ended)"
tui_keys F3
expect "missing payload is explained" "Paste them again to send."
forbid_input "display label is never restored as plain text" "4 lines"
if [ "$(wc -l < "$provider_requests")" -eq 3 ]; then _pass "no automatic resend"
else _fail "unexpected requests after resume"; fi
tui_quit
e2e_done
