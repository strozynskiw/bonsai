"""Visible tests for environment handling."""

import unittest

from app.env import config_path, read_env


class EnvTest(unittest.TestCase):
    def test_reads_known_variables(self):
        values = read_env({"APP_HOST": "example.com", "APP_PORT": "9000", "OTHER": "x"})
        self.assertEqual(values, {"host": "example.com", "port": "9000"})

    def test_ignores_unknown_variables(self):
        self.assertEqual(read_env({"SOMETHING": "1"}), {})

    def test_config_path_defaults(self):
        self.assertEqual(config_path({}), "app.json")

    def test_config_path_from_environment(self):
        self.assertEqual(config_path({"APP_CONFIG": "custom.json"}), "custom.json")


if __name__ == "__main__":
    unittest.main()
