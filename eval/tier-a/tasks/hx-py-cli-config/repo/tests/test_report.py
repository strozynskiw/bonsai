"""Visible tests for the config report and logging helpers."""

import contextlib
import io
import os
import tempfile
import unittest

from app.__main__ import run
from app.defaults import Config
from app.logging import logging_config
from app.report import as_dict, describe_config


class ReportTest(unittest.TestCase):
    def test_describe_config(self):
        self.assertEqual(
            describe_config(Config()),
            "host=127.0.0.1\nport=8080\ntimeout=30.0s\ndebug=off\nlog_level=info",
        )

    def test_as_dict(self):
        self.assertEqual(
            as_dict(Config(host="example.com", port=9000)),
            {
                "host": "example.com",
                "port": 9000,
                "timeout": 30.0,
                "debug": False,
                "log_level": "info",
            },
        )

    def test_logging_config_uses_the_log_level(self):
        payload = logging_config(Config(log_level="warning", debug=True))
        self.assertEqual(payload["level"], 30)
        self.assertEqual(payload["root"]["level"], 30)
        self.assertIs(payload["debug"], True)

    def test_run_prints_the_configuration(self):
        buffer = io.StringIO()
        with tempfile.TemporaryDirectory() as tmp:
            previous = os.getcwd()
            os.chdir(tmp)
            try:
                with contextlib.redirect_stdout(buffer):
                    self.assertEqual(run([]), 0)
            finally:
                os.chdir(previous)
        self.assertIn("port=8080", buffer.getvalue())


if __name__ == "__main__":
    unittest.main()
