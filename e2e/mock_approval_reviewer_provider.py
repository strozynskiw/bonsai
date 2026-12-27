#!/usr/bin/env python3
"""Serve the agent model and the approval reviewer's model.

The agent runs three commands. The reviewer allows the first and leaves the
second to the user. It must never see the third."""

import json
import sys
from pathlib import Path

from mock_completion_provider import CompletionHandler, CompletionServer

COMMANDS = ["echo REVIEW_ONE", "echo REVIEW_TWO", "rm -rf review-three"]


class ApprovalReviewerHandler(CompletionHandler):
    def do_GET(self):
        self.reply(
            "application/json",
            json.dumps({"data": [{"id": "mock-model"}, {"id": "mock-judge"}]}),
        )

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        self.server.record_request(payload)
        finish = "stop"
        if payload["model"] == "mock-judge":
            question = json.dumps(payload["messages"])
            decision = "allow" if "REVIEW_ONE" in question else "ask"
            delta = {"content": json.dumps({
                "decision": decision,
                "reason": f"the mock judge says {decision}",
            })}
        else:
            ran = sum(message.get("role") == "tool" for message in payload["messages"])
            if ran < len(COMMANDS):
                finish = "tool_calls"
                delta = {"tool_calls": [{
                    "index": 0,
                    "id": f"review-{ran}",
                    "type": "function",
                    "function": {
                        "name": "bash",
                        "arguments": json.dumps({"command": COMMANDS[ran]}),
                    },
                }]}
            else:
                delta = {"content": "REVIEW_RUN_FINISHED"}
        chunks = [
            {"choices": [{"delta": delta}]},
            {"choices": [{"delta": {}, "finish_reason": finish}]},
            {"choices": [], "usage": {"prompt_tokens": 300, "completion_tokens": 10}},
        ]
        body = "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks)
        self.reply("text/event-stream", body + "data: [DONE]\n\n")

    def reply(self, content_type, text):
        body = text.encode()
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass


if __name__ == "__main__":
    ready, log = map(Path, sys.argv[1:])
    log.write_text("", encoding="utf-8")
    with CompletionServer(("127.0.0.1", 0), log) as server:
        server.RequestHandlerClass = ApprovalReviewerHandler
        ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
        server.serve_forever()
