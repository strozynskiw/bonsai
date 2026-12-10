"""Visible tests for the JSON config loader."""

import json
import os
import tempfile
import unittest

from app.errors import ConfigError
from app.loader import default_path, load_file


class LoaderTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)

    def write(self, name, text):
        path = os.path.join(self.directory.name, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(text)
        return path

    def test_reads_a_json_object(self):
        path = self.write("settings.json", json.dumps({"host": "example.com", "port": 9000}))
        self.assertEqual(load_file(path), {"host": "example.com", "port": 9000})

    def test_missing_file_is_empty(self):
        self.assertEqual(load_file(os.path.join(self.directory.name, "nope.json")), {})

    def test_invalid_json_is_reported(self):
        path = self.write("broken.json", "{")
        with self.assertRaises(ConfigError):
            load_file(path)

    def test_non_object_is_reported(self):
        path = self.write("list.json", "[1, 2]")
        with self.assertRaises(ConfigError):
            load_file(path)

    def test_default_path(self):
        self.assertEqual(default_path(), "app.json")


if __name__ == "__main__":
    unittest.main()
