#!/usr/bin/env bash
# Subagents that write in parallel leave the project alone, and what they wrote
# outlives a killed process.
set -uo pipefail
# shellcheck source=e2e/lib.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "56_parallel_writers: tasks write in worktrees of their own"

mkdir -p "$E2E_HOME/grove"
cd "$E2E_HOME/grove" || exit 1
git init -q -b main
git config user.name Test
git config user.email test@example.invalid
printf 'committed\n' > notes.txt
git add .
git commit -qm start
printf 'not committed yet\n' > notes.txt
mkdir -p "$E2E_BONSAI_HOME/agents"
cat > "$E2E_BONSAI_HOME/agents/writer.md" <<'EOF'
---
name: writer
description: Writes one part of a change
tools: [read, write]
---
Write your part.
EOF
requests="$E2E_EVIDENCE/requests.jsonl"
ready="$E2E_HOME/url"
PYTHONPATH="$E2E_LIB_DIR" python3 - "$ready" "$requests" <<'PY' &
import json, sys, time
from pathlib import Path
from mock_batching_provider import BatchingServer, SCRIPT


class WriterServer(BatchingServer):
    """The parent starts two writers. Each reads, writes its version, then
    either finishes or never answers."""

    def record_request(self, payload):
        super().record_request(payload)
        messages = payload["messages"]
        done = sum(message["role"] == "tool" for message in messages)
        if any(tool["function"]["name"] == "agent" for tool in payload.get("tools", [])):
            return 2 if done else 1
        if "WRITER MAPLE" in json.dumps(messages):
            return 10 + done
        if done == 2:
            time.sleep(600)
        return 20 + done


def call(name, **arguments):
    return ("", [{"name": name, "arguments": json.dumps(arguments)}])


ready, requests = map(Path, sys.argv[1:])
requests.write_text("")
SCRIPT.clear()
SCRIPT[1] = call("agent", tasks=[
    {"id": "maple", "agent": "writer", "prompt": "WRITER MAPLE"},
    {"id": "birch", "agent": "writer", "prompt": "WRITER BIRCH"},
])
SCRIPT[2] = ("Both parts are ready.", [])
for first, text in ((10, "maple\n"), (20, "birch\n")):
    SCRIPT[first] = call("read", path="notes.txt")
    SCRIPT[first + 1] = call("write", path="notes.txt", content=text)
    SCRIPT[first + 2] = ("My part is written.", [])
with WriterServer(("127.0.0.1", 0), requests) as server:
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

recovery() { BONSAI_HOME="$E2E_BONSAI_HOME" "$BONSAI_BIN" recovery "$@"; }
id_of() { recovery list | grep "task $1 " | cut -f1; }
worktree_of() { recovery inspect "$(id_of "$1")" | sed -n 's/^Worktree: //p'; }

tui_start 120 40 "Choose what this project may do" keep || e2e_done
tui_keys Enter
expect_meta "the project is trusted" "Coding ·"
# Trust applies from the next launch.
tui_quit || e2e_done
tui_start 120 40 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock provider" "Coding · mock-model"
tui_keys "Write both parts" Enter
expect "both tasks show on one card" "maple, birch"
for _ in {1..100}; do
  recovery list | grep "task maple" | grep -q ready && [ -n "$(id_of birch)" ] && break
  sleep 0.15
done
recovery list | grep "task maple" | grep -q ready \
  && _pass "the finished task waits to be applied" || _fail "maple is not ready"
recovery list | grep "task birch" | grep -q live \
  && _pass "the other one is still working" || _fail "birch is not live"
sleep 1
[ "$(<notes.txt)" = "not committed yet" ] \
  && _pass "the project is unchanged" || _fail "a task changed the project"

# No chance to clean up: the process itself dies, not only its terminal.
pkill -KILL -P "$(tx list-panes -t "$E2E_SESSION" -F '#{pane_pid}')" \
  || _fail "Bonsai could not be killed"
for _ in {1..40}; do
  recovery list | grep "task birch" | grep -q stale && break
  sleep 0.15
done
recovery list | grep "task birch" | grep -q stale \
  && _pass "its worktree is free at once" || _fail "birch is not stale: $(recovery list)"
# Close the reader before each command starts. Unlike grep -q, this
# exercises the broken pipe even when all lines fit in one write.
if BONSAI_HOME="$E2E_BONSAI_HOME" python3 - "$BONSAI_BIN" "$(id_of birch)" <<'PY'
import os
import subprocess
import sys

binary, point = sys.argv[1:]
for args in (["list"], ["inspect", point], ["diff", point]):
    reader, writer = os.pipe()
    os.close(reader)
    with os.fdopen(writer, "wb") as stream:
        subprocess.run([binary, "recovery", *args], stdout=stream, check=True)
PY
then
  _pass "recovery accepts an early reader exit"
else
  _fail "a recovery command failed on a closed pipe"
fi
recovery inspect "$(id_of birch)" | grep -q "birch (writer), did not finish" \
  && _pass "it is known to be unfinished" || _fail "inspect does not say so"
[ "$(cat "$(worktree_of birch)/notes.txt")" = "birch" ] \
  && _pass "what it wrote is kept" || _fail "birch's file is gone"

# A killed session counts as open until its heartbeat is old enough.
python3 - "$E2E_BONSAI_HOME/bonsai.db" <<'PY' || _fail "could not age the heartbeat"
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute("UPDATE sessions SET last_heartbeat_ms = 0")
PY
E2E_BONSAI_ARGS=(--continue)
tui_start 120 40 '(Coding|Planning) ·' || e2e_done
expect "continuing names what is left" "2 results of subagents are not applied yet"
expect "and how it ended" "birch (writer), did not finish"
tui_quit || e2e_done

recovery merge "$(id_of maple)" >/dev/null && [ "$(<notes.txt)" = "maple" ] \
  && _pass "one result is applied" || _fail "maple was not applied"
recovery merge "$(id_of birch)" >/dev/null 2>&1 \
  && _fail "a conflicting result was applied" || _pass "the conflicting one is refused"
[ "$(<notes.txt)" = "maple" ] && _pass "the project keeps the first" || _fail "the project changed"
recovery discard "$(id_of birch)" >/dev/null \
  && _pass "it can be thrown away" || _fail "discard failed"
e2e_done
