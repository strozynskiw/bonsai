#!/usr/bin/env python3
"""Loopback provider and inert MCP server for read-only delegation coverage."""

import json
import sys
from pathlib import Path

from mock_batching_provider import BatchingServer, SCRIPT


class SubagentServer(BatchingServer):
    def record_request(self, payload):
        super().record_request(payload)
        names = [tool["function"]["name"] for tool in payload.get("tools", [])]
        if "agent" not in names:
            if any("DISCOVERY_FIXTURE" in str(m.get("content")) for m in payload["messages"]):
                # Stop after one discovery, even if the schema failed to load.
                return 2 if any(m["role"] == "tool" for m in payload["messages"]) else 8
            if any(
                message.get("role") == "system"
                and "SCOPED_SKILL_AGENT" in message.get("content", "")
                for message in payload["messages"]
            ):
                if any(
                    "[Bonsai trusted system context" in message.get("content", "")
                    and "DELEGATED_SKILL_BODY" in message.get("content", "")
                    for message in payload["messages"]
                ):
                    return 5
                if any(message.get("role") == "tool" for message in payload["messages"]):
                    return 6
                return 4
            return 2
        calls = {call.get("id"): call.get("function", {}).get("name")
                 for message in payload["messages"]
                 for call in message.get("tool_calls") or []}
        if any(message.get("role") == "tool" and calls.get(message.get("tool_call_id")) == "agent"
               for message in payload["messages"]):
            return 3
        return 1 if any(name.startswith("mcp__") for name in names) else 7


def serve_mcp():
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        method = request["method"]
        if method == "initialize":
            result = {
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "readonly-regression", "version": "1"},
            }
        elif method == "tools/list":
            result = {"tools": [{
                "name": "echo",
                "description": "Inert regression fixture",
                "inputSchema": {"type": "object", "properties": {}},
            }]}
        else:
            result = {}
        print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)


def main():
    if sys.argv[1:] == ["--mcp"]:
        serve_mcp()
        return
    ready_file, request_log = map(Path, sys.argv[1:])
    request_log.write_text("", encoding="utf-8")
    SCRIPT.clear()
    SCRIPT[1] = ("", [
        {"name": "agent", "arguments": json.dumps({
            "agent": name,
            "prompt": ("DISCOVERY_FIXTURE: load the question schema without asking a question."
                       if name == "explore" else "Read-only analysis: report the fixture result."),
            "run_in_background": True,
        })}
        for name in ("explore", "research", "review", "security-review", "skill-reader")
    ])
    SCRIPT[2] = ("Read-only subagent completed.", [])
    SCRIPT[3] = ("Background delegation verified.", [])
    SCRIPT[4] = ("", [{"name": "skill", "arguments": '{"name":"trace-fixture"}'}])
    SCRIPT[5] = ("Loaded trace-fixture.", [])
    SCRIPT[6] = ("The skill did not load.", [])
    SCRIPT[7] = ("", [{"name": "discover_tools", "arguments": '{"query":"regression"}'}])
    SCRIPT[8] = ("", [{"name": "discover_tools", "arguments": '{"query":"question"}'}])
    with SubagentServer(("127.0.0.1", 0), request_log) as server:
        ready_file.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
        server.serve_forever()


if __name__ == "__main__":
    main()
