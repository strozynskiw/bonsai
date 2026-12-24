#!/usr/bin/env python3
"""Ask to run a command a moment after the request, while the user types."""

import sys
import time
from pathlib import Path

from mock_compound_permission_provider import CompoundPermissionHandler
from mock_completion_provider import CompletionServer


class LatePermissionHandler(CompoundPermissionHandler):
    def do_POST(self):
        time.sleep(2)
        super().do_POST()


if __name__ == "__main__":
    ready, log, marker = map(Path, sys.argv[1:])
    log.write_text("", encoding="utf-8")
    with CompletionServer(("127.0.0.1", 0), log) as server:
        server.marker = marker
        server.RequestHandlerClass = LatePermissionHandler
        ready.write_text(f"http://127.0.0.1:{server.server_port}/v1", encoding="utf-8")
        server.serve_forever()
