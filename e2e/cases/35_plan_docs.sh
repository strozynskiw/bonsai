#!/usr/bin/env bash
# Verify a Plan-mode attachment through the real composer and provider wire.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "35_plan_docs: turn-scoped local documentation"

docs="$E2E_HOME/Graph API"
mkdir -p "$docs"
echo 'GRAPH_DOCS_FIXTURE: GET /users' > "$docs/users.md"
provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_EVIDENCE/provider-requests.jsonl"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$provider_ready" "$provider_requests" "$docs/users.md" <<'PY' &
import json
import sys
from pathlib import Path

from mock_batching_provider import BatchingServer, SCRIPT

ready, requests, page = map(Path, sys.argv[1:])
read_doc = {"name": "read_docs", "arguments": json.dumps({"operation": "read", "path": str(page)})}
SCRIPT.clear()
SCRIPT.update({
    1: ("", [read_doc]),
    2: ("First documentation turn finished.", []),
    3: ("", [read_doc]),
    4: ("Second documentation turn finished.", []),
})
with BatchingServer(("127.0.0.1", 0), requests) as server:
    ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
    server.serve_forever()
PY
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"

tui_start 180 55 'Coding ·' || e2e_done
expect_meta "chat is ready" "Coding ·"
tui_keys BTab
expect_meta "Plan mode is active" "Planning ·"
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model is selected in Plan mode" "Planning · mock-model"
tui_keys "Use @{${docs}} to look up the users endpoint." Enter
expect "attached turn finishes" "First documentation turn finished."
tui_keys "Try that directory again." Enter
expect "later turn finishes" "Second documentation turn finished."

python3 - "$provider_requests" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as stream:
    requests = [json.loads(line) for line in stream]

assert len(requests) == 4, len(requests)
tools = {tool["function"]["name"] for tool in requests[0]["tools"]}
assert "read_docs" in tools and "write" not in tools and "edit" not in tools
assert any("Attached documentation directory" in str(message["content"]) for message in requests[0]["messages"])

def last_tool(request):
    return [message["content"] for message in request["messages"] if message["role"] == "tool"][-1]

assert "GRAPH_DOCS_FIXTURE: GET /users" in last_tool(requests[1]), last_tool(requests[1])
assert "outside this turn's attached documentation directories" in last_tool(requests[3]), last_tool(requests[3])
# A stale tool call still reaches the normal rejection path, even though
# the expired schema is no longer advertised.
for index, request in enumerate(requests):
    names = {tool["function"]["name"] for tool in request["tools"]}
    assert ("read_docs" in names) == (index < 2), index

PY
e2e_done
