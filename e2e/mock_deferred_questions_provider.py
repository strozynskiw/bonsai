#!/usr/bin/env python3
"""Ask two questions while reading a file, then finish once both are answered."""

import json
import sys
from pathlib import Path

from mock_completion_provider import CompletionServer
from mock_deny_and_explain_provider import DenyAndExplainHandler


class DeferredQuestionsHandler(DenyAndExplainHandler):
    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        request = self.server.record_request(payload)
        text = json.dumps(payload.get("messages", []))
        finish = "stop"
        if request == 1:
            finish = "tool_calls"
            calls = [
                self.question("Which report format?", "Table", "Summary"),
                self.question("Which release name?", "Oak", "Elm"),
                self.call("read", {"path": "notes.txt"}),
            ]
            delta = {"tool_calls": [
                {**call["tool_calls"][0], "index": index, "id": f"call-{index}"}
                for index, call in enumerate(calls)
            ]}
        elif "Selected: Summary" in text and "Selected: Elm" in text:
            delta = {"content": "BOTH_ANSWERS_OK"}
        else:
            delta = {"content": "Read the notes."}
        self.close_connection = True
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        for chunk in [
            {"choices": [{"index": 0, "delta": delta}]},
            {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
        ]:
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def question(self, text, *labels):
        return self.call("question", {
            "question": text,
            "options": [{"label": label} for label in labels],
        })


if __name__ == "__main__":
    ready, log = map(Path, sys.argv[1:])
    log.write_text("", encoding="utf-8")
    with CompletionServer(("127.0.0.1", 0), log) as server:
        server.RequestHandlerClass = DeferredQuestionsHandler
        ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
        server.serve_forever()
