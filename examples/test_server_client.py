"""Offline checks for the experimental Python client."""
from contextlib import redirect_stderr, redirect_stdout
import http.client
import io
import json
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch
import urllib.error

CLIENT = str(Path(__file__).with_name("server_client.py"))
print_events = runpy.run_path(CLIENT)["print_events"]


class LostReplyTest(unittest.TestCase):
    def failed_request(self, error, *args, status=1):
        argv = [CLIENT, "--url", "http://127.0.0.1:9", "--token-file", "mock", *args]
        with (patch.object(sys, "argv", argv), patch.object(Path, "read_text", return_value="fixture"),
              patch("urllib.request.OpenerDirector.open", side_effect=error) as send,
              redirect_stdout(io.StringIO()) as out, redirect_stderr(io.StringIO()) as err):
            with self.assertRaises((SystemExit, KeyboardInterrupt)) as stopped:
                runpy.run_path(CLIENT, run_name="__main__")
        self.assertIsInstance(stopped.exception, SystemExit)
        self.assertEqual(stopped.exception.code, status)
        self.assertEqual(out.getvalue(), "")
        send.assert_called_once()
        return send.call_args.args[0].data, err.getvalue()

    def test_lost_reply_preserves_generated_id_without_resending(self):
        for error in (http.client.IncompleteRead(b"private fragment"), TimeoutError(),
                      urllib.error.HTTPError("url", 500, "", {}, io.BytesIO())):
            with self.subTest(error=type(error)):
                data, warning = self.failed_request(error, "create")
                self.assertIn("outcome unknown", warning)
                self.assertIn("--request-id " + json.loads(data)["request_id"], warning)
                self.assertNotIn("private fragment", warning)

    def test_interrupted_stop_keeps_the_callers_id(self):
        data, warning = self.failed_request(KeyboardInterrupt(), "--request-id", "stop-1",
                                            "interrupt", "12", "--run-id", "run-1", status=130)
        self.assertEqual(json.loads(data), {"run_id": "run-1", "request_id": "stop-1"})
        self.assertIn("same --request-id", warning)

    def test_read_and_known_conflict_do_not_suggest_a_mutation_retry(self):
        error = urllib.error.HTTPError("url", 409, "", {"Bonsai-API-Version": "experimental-v0"},
                                       io.BytesIO(b'{"error":{"code":"interrupt_conflict"}}'))
        _, warning = self.failed_request(error, "interrupt", "12", "--run-id", "old")
        self.assertIn("HTTP Error 409: interrupt_conflict", warning)
        self.assertNotIn("--request-id", warning)
        _, warning = self.failed_request(http.client.IncompleteRead(b"private fragment"), "list")
        self.assertNotIn("--request-id", warning)
        self.assertNotIn("private fragment", warning)


class EventStreamTest(unittest.TestCase):
    def test_only_complete_frames_reach_stdout(self):
        for newline in ("\n", "\r\n"):
            first = (": ping\n\nevent: reset\ndata: {}\n\n"
                     "event: snapshot\ndata: {}\nid: first\n\n").replace("\n", newline)
            event = "event: event\ndata: {\ndata: \"text\": \"工具\"}\nid: next\n\n".replace("\n", newline)
            encoded = event.encode()
            for cut in range(1, len(encoded)):
                with self.subTest(newline=newline, cut=cut), redirect_stdout(io.StringIO()) as out:
                    with self.assertRaisesRegex(ValueError, "Incomplete event"):
                        print_events(io.BytesIO(first.encode() + encoded[:cut]))
                    self.assertEqual(out.getvalue(), first)
            with redirect_stdout(io.StringIO()) as out:
                print_events(io.BytesIO(first.encode() + encoded))
            self.assertEqual(out.getvalue(), first + event)

    def test_oversized_unterminated_frame_is_bounded(self):
        stream = io.BytesIO(b"data: " + b"x" * (9 * 1024 * 1024))
        with redirect_stdout(io.StringIO()) as out:
            with self.assertRaisesRegex(ValueError, "too large"):
                print_events(stream)
        self.assertEqual(out.getvalue(), "")
        self.assertLess(stream.tell(), len(stream.getbuffer()))


if __name__ == "__main__":
    unittest.main()
