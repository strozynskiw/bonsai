"""Visible tests for the CLI."""

import unittest

from app.cli import build_parser, main
from app.defaults import Config


class CliTest(unittest.TestCase):
    def test_defaults_without_arguments(self):
        self.assertEqual(main([], {}), Config())

    def test_host_flag(self):
        self.assertEqual(main(["--host", "example.com"], {}).host, "example.com")

    def test_port_flag(self):
        self.assertEqual(main(["--port", "9000"], {}).port, 9000)

    def test_parser_accepts_every_flag(self):
        args = build_parser().parse_args(
            ["--config", "custom.json", "--log-level", "debug"]
        )
        self.assertEqual(args.config, "custom.json")
        self.assertEqual(args.log_level, "debug")


if __name__ == "__main__":
    unittest.main()
