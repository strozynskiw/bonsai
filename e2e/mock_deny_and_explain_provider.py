#!/usr/bin/env python3
"""Ask to write one file, then do what the user's refusal says instead."""

import json
import sys
from pathlib import Path

from mock_completion_provider import CompletionHandler, CompletionServer

REASON = "Use second.txt"


class DenyAndExplainHandler(CompletionHandler):
    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        request = self.server.record_request(payload)
        heard = sum(
            str(message.get("content", "")).count(REASON)
            for message in payload.get("messages", [])
        )
        finish = "tool_calls"
        if request == 1:
            delta = self.write("first.txt")
        elif request == 2 and heard == 1:
            delta = self.write("second.txt")
        elif request == 3 and heard == 1:
            delta = self.call("question", {
                "question": "Which name should the release have?",
                "options": [{"label": "Oak"}, {"label": "Elm"}],
                "wait_for_answer": True,
            })
        else:
            finish = "stop"
            answers = [
                str(message.get("content", ""))
                for message in payload.get("messages", [])
                if message.get("role") == "tool"
            ]
            named = bool(answers) and answers[-1] == "Custom answer: Birch"
            delta = {"content": "DENY_EXPLAIN_OK" if named else "DENY_EXPLAIN_BROKEN"}
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            for chunk in [
                {"choices": [{"index": 0, "delta": delta}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
            ]:
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            pass

    def write(self, name):
        return self.call("write", {"path": name, "content": "text\n"})

    def call(self, name, arguments):
        return {"tool_calls": [{
            "index": 0,
            "id": f"{name}-{len(json.dumps(arguments))}-{arguments.get('path', '')}",
            "type": "function",
            "function": {"name": name, "arguments": json.dumps(arguments)},
        }]}


if __name__ == "__main__":
    ready, log = map(Path, sys.argv[1:])
    log.write_text("", encoding="utf-8")
    with CompletionServer(("127.0.0.1", 0), log) as server:
        server.RequestHandlerClass = DenyAndExplainHandler
        ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
        server.serve_forever()
