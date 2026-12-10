"""Visible tests for the defaults and the Config type."""

import unittest
from dataclasses import FrozenInstanceError

from app.defaults import DEFAULTS, LOG_LEVELS, Config


class DefaultsTest(unittest.TestCase):
    def test_config_defaults(self):
        self.assertEqual(
            Config(),
            Config(
                host="127.0.0.1",
                port=8080,
                timeout=30.0,
                debug=False,
                log_level="info",
            ),
        )

    def test_defaults_dict_matches_the_dataclass(self):
        config = Config()
        self.assertEqual(
            {key: getattr(config, key) for key in DEFAULTS},
            DEFAULTS,
        )

    def test_log_levels(self):
        self.assertEqual(LOG_LEVELS, ("debug", "info", "warning", "error"))

    def test_config_is_frozen(self):
        config = Config()
        with self.assertRaises(FrozenInstanceError):
            config.port = 1  # type: ignore[misc]


if __name__ == "__main__":
    unittest.main()
