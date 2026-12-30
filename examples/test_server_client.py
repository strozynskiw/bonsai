"""Offline checks for the experimental Python client's event output."""
from contextlib import redirect_stdout
import io
from pathlib import Path
import runpy
import unittest

print_events = runpy.run_path(str(Path(__file__).with_name("server_client.py")))["print_events"]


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
