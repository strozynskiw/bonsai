"""Offline ACP v1 example for 'bonsai review external'. Python standard library only.

Scan the text supplied by Bonsai for newly added conflict markers and Python
debugger stops. Never open repository files or evaluate the patch as code.
"""

import json
import re
import sys


def findings(prompt):
    path = None
    line = None
    header = False
    for row in prompt.partition("\nGit patch follows\n")[2].splitlines():
        if row.startswith("diff --git "):
            path, line, header = None, None, True
        elif header and row.startswith("+++ b/"):
            path, header = row[6:].rstrip("\t"), False
        elif match := re.match(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@", row):
            line = int(match[1])
            header = False
        elif path and line is not None and row.startswith(("+", " ")):
            if row.startswith("+"):
                code = row[1:].strip()
                if code.startswith(("<<<<<<< ", ">>>>>>> ")):
                    yield f"{path}:{line}: Unresolved merge conflict marker"
                if path.endswith(".py") and code.startswith(("breakpoint()", "pdb.set_trace()")):
                    yield f"{path}:{line}: Interactive debugger can block unattended execution"
            line += 1


def send(**fields):
    print(json.dumps({"jsonrpc": "2.0", **fields}), flush=True)


def main():
    for frame in sys.stdin:
        request = json.loads(frame)
        method = request["method"]
        if method == "session/cancel":
            return
        if method == "initialize":
            result = {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []}
        elif method == "session/new":
            result = {"sessionId": "offline"}
        elif method == "session/prompt":
            prompt = request["params"]["prompt"][0]["text"]
            messages = list(findings(prompt)) or ["No conflict markers or Python debugger stops found."]
            for message in messages:
                send(method="session/update", params={
                    "sessionId": "offline",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": message + "\n"},
                    },
                })
            result = {"stopReason": "end_turn"}
        else:
            send(id=request["id"], error={"code": -32601, "message": "Method not found"})
            continue
        send(id=request["id"], result=result)


if __name__ == "__main__":
    main()
