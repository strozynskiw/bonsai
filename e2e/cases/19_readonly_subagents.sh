#!/usr/bin/env bash
# Built-ins must launch in the background even with MCP configured.
set -euo pipefail
source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib.sh"
e2e_begin "19_readonly_subagents: scoped skills and MCP boundaries"

provider_ready="$E2E_HOME/provider-url"
provider_requests="$E2E_HOME/provider-requests.jsonl"
python3 "$E2E_LIB_DIR/mock_subagent_provider.py" "$provider_ready" "$provider_requests" &
E2E_HELPER_PID=$!
for _ in {1..40}; do
  [ -s "$provider_ready" ] && break
  sleep 0.05
done
[ -s "$provider_ready" ] || { _fail "provider did not start"; e2e_done; }
E2E_PROVIDER_BASE_URL="$(<"$provider_ready")"
mkdir -p "$E2E_BONSAI_HOME/agents" "$E2E_BONSAI_HOME/skills/trace-fixture"
cat > "$E2E_BONSAI_HOME/agents/skill-reader.md" <<'EOF'
---
name: skill-reader
description: Loads a skill to verify scoped delegation
tools: [read, skill]
---
SCOPED_SKILL_AGENT
EOF
cat > "$E2E_BONSAI_HOME/skills/trace-fixture/SKILL.md" <<'EOF'
---
name: trace-fixture
description: Traces code for the test
---
DELEGATED_SKILL_BODY
EOF
cat > "$E2E_BONSAI_HOME/config.toml" <<EOF
schema_version = 1
[mcp.servers.regression]
transport = "stdio"
command = "$(command -v python3)"
args = ["$E2E_LIB_DIR/mock_subagent_provider.py", "--mcp"]
capabilities = ["read"]
EOF

tui_start 180 55 || e2e_done
tui_keys "/model openai-compatible:mock-model" Enter
expect_meta "mock model selected" "Coding · mock-model"
tui_keys "/autonomy yolo" Enter
tui_keys "Verify background read-only delegation" Enter
expect "parent completes delegation" "Background delegation verified."
forbid "background gate does not reject built-ins" "only supported for read-only"

# Check actual wire results, not only a scripted final answer.
python3 - "$provider_requests" "$E2E_EVIDENCE/provider-requests.jsonl" <<'PY'
import json
import sys
import time

# Launch acknowledgements precede the children's first provider requests.
deadline = time.monotonic() + 15
def system_text(payload):
    return "\n".join(str(m.get("content", "")) for m in payload["messages"] if m.get("role") == "system")

def names(payload):
    return [t["function"]["name"] for t in payload.get("tools", [])]

def loaded_skill(payload):
    return any(
        "[Bonsai trusted system context" in str(message.get("content", ""))
        and "DELEGATED_SKILL_BODY" in str(message.get("content", ""))
        for message in payload["messages"]
    )

while True:
    with open(sys.argv[1], encoding="utf-8") as stream:
        # Ignore a final partial JSONL row while the provider is appending it.
        requests = [json.loads(line) for line in stream if line.endswith("\n")]
    children = [p for p in requests if "agent" not in names(p)]
    if (len(children) >= 7 and any(loaded_skill(p) for p in children)) or time.monotonic() >= deadline:
        break
    time.sleep(0.05)
with open(sys.argv[2], "w", encoding="utf-8") as evidence:
    for request in requests:
        evidence.write(json.dumps(request) + "\n")
parents = [p for p in requests if any(t["function"]["name"] == "agent" for t in p.get("tools", []))]
assert not any(t["function"]["name"].startswith("mcp__") for t in parents[0]["tools"]), "MCP schemas must start lazy"
assert any(t["function"]["name"].startswith("mcp__") for parent in parents for t in parent["tools"]), "MCP fixture was not discovered"
assert any(call.get("function", {}).get("name") == "discover_tools"
           for parent in parents for message in parent["messages"]
           for call in message.get("tool_calls") or []), "parent did not explicitly discover MCP"
results = "\n".join(str(m.get("content", "")) for p in parents for m in p["messages"] if m.get("role") == "tool")
for name in ("explore", "research", "review", "security-review", "skill-reader"):
    assert f"({name}). I will resume when it finishes." in results, f"{name} did not launch in background: {results}"
assert len(children) >= 7, f"only {len(children)} child requests observed"
assert all(not t["function"]["name"].startswith("mcp__") for p in children for t in p.get("tools", [])), "child inherited MCP"
for child in children:
    system = system_text(child)
    assert "## Skills" in system and "trace-fixture" in system
    available = system.split("## Available tools\n", 1)[1].splitlines()[0]
    assert [name.strip("`") for name in available.split(", ")] == names(child)
    for tool in child.get("tools", []):
        if tool["function"]["name"] == "discover_tools":
            description = tool["function"]["description"]
            assert "terminal" not in description and "MCP" not in description, description
            assert "question" in description or "already loaded" in description, description
scoped = [p for p in children if "SCOPED_SKILL_AGENT" in system_text(p)]
assert len(scoped) == 2 and all(names(p) == ["read", "skill"] for p in scoped)
assert loaded_skill(scoped[1]), "scoped skill did not load"
# Count each invocation once, rather than counting a growing conversation
# prefix repeatedly. The restricted skill reader should never need discovery.
def calls(payloads, name):
    return {call["id"] for payload in payloads for msg in payload["messages"]
            for call in msg.get("tool_calls") or [] if call["function"]["name"] == name}

explore = [p for p in children if any("DISCOVERY_FIXTURE" in str(m.get("content"))
                                     for m in p["messages"] if m["role"] == "user")]
assert len(explore) == 2
assert "question" not in names(explore[0]) and "question" in names(explore[1])
assert len(calls(explore, "discover_tools")) == 1
assert not calls(scoped, "discover_tools")
discoveries = len(calls(children, "discover_tools"))
print(f"delegation: {len(children)} child requests, {discoveries} child discoveries, "
      f"{len(calls(parents, 'discover_tools'))} parent discoveries, "
      f"skill loaded on request {next(i for i, p in enumerate(scoped, 1) if loaded_skill(p))}")
assert discoveries == 1 and len(calls(scoped, "skill")) == 1
assert len(calls(parents, "discover_tools")) == 1
print("PASS: delegated grants matched the prompts and the scoped skill loaded")
PY
# Work must capture the registry without a prior visit to /subagents.
tui_keys "/work" Enter
expect "all five agents listed once" "Jobs 5"
expect "first delegated run" "sub-1"
expect "last delegated run" "sub-5"
tui_keys Enter
expect "selected agent opens" "Agent snapshot"
tui_keys Escape
expect "agent details return to Work" "Work · This session"
tui_keys Escape
expect "Work returns to the chat" "Background delegation verified."
# Closing the pane makes the shared screen-settle helper fail under errexit.
printf '%04d /quit Enter\n' "$E2E_LAUNCH_SEQUENCE" >> "$E2E_EVIDENCE/inputs.log"
tx send-keys -t "$E2E_SESSION" "/quit" Enter
for _ in {1..60}; do
  tui_alive || break
  sleep 0.1
done
if tui_alive; then
  _fail "TUI did not exit cleanly"
fi
e2e_done
