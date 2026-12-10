"""Hidden checks for layer precedence, coercion and validation."""

import contextlib
import json
import os
import tempfile
import unittest

from app.cli import main
from app.errors import ConfigError


@contextlib.contextmanager
def workdir():
    """Run inside an empty directory so no stray ``app.json`` leaks in."""
    with tempfile.TemporaryDirectory() as tmp:
        previous = os.getcwd()
        os.chdir(tmp)
        try:
            yield tmp
        finally:
            os.chdir(previous)


def write_config(tmp, name, payload):
    path = os.path.join(tmp, name)
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(payload, handle)
    return path


class HiddenDefaults(unittest.TestCase):
    def test_defaults_are_typed(self):
        with workdir():
            config = main([], {})
        self.assertEqual(config.host, "127.0.0.1")
        self.assertEqual(config.port, 8080)
        self.assertEqual(config.timeout, 30.0)
        self.assertIs(config.debug, False)
        self.assertEqual(config.log_level, "info")
        self.assertIs(type(config.port), int)
        self.assertIs(type(config.timeout), float)
        self.assertIs(type(config.debug), bool)


class HiddenPrecedence(unittest.TestCase):
    def test_file_overrides_defaults(self):
        with workdir() as tmp:
            path = write_config(
                tmp,
                "settings.json",
                {"host": "0.0.0.0", "port": 9000, "timeout": 5, "debug": True, "log_level": "warning"},
            )
            config = main([], {"APP_CONFIG": path})
        self.assertEqual(config.host, "0.0.0.0")
        self.assertEqual(config.port, 9000)
        self.assertEqual(config.timeout, 5.0)
        self.assertIs(config.debug, True)
        self.assertEqual(config.log_level, "warning")

    def test_environment_overrides_file(self):
        with workdir() as tmp:
            path = write_config(tmp, "settings.json", {"port": 9000, "host": "filehost"})
            config = main([], {"APP_CONFIG": path, "APP_PORT": "9100", "APP_HOST": "envhost"})
        self.assertEqual(config.port, 9100)
        self.assertEqual(config.host, "envhost")

    def test_flags_override_environment(self):
        with workdir() as tmp:
            path = write_config(tmp, "settings.json", {"port": 9000})
            config = main(
                ["--port", "9200"],
                {"APP_CONFIG": path, "APP_PORT": "9100"},
            )
        self.assertEqual(config.port, 9200)

    def test_passing_a_flag_does_not_reset_the_other_keys(self):
        with workdir() as tmp:
            path = write_config(tmp, "settings.json", {"host": "filehost", "port": 9000})
            config = main(["--port", "9200"], {"APP_CONFIG": path, "APP_HOST": "envhost"})
        self.assertEqual(config.port, 9200)
        self.assertEqual(config.host, "envhost")

    def test_untouched_flags_do_not_override_lower_layers(self):
        with workdir() as tmp:
            path = write_config(
                tmp,
                "settings.json",
                {"host": "filehost", "port": 9000, "timeout": 7, "log_level": "error"},
            )
            config = main([], {"APP_CONFIG": path})
            from_env = main([], {"APP_CONFIG": path, "APP_TIMEOUT": "2.5"})
        self.assertEqual(config.host, "filehost")
        self.assertEqual(config.port, 9000)
        self.assertEqual(config.timeout, 7.0)
        self.assertEqual(config.log_level, "error")
        self.assertEqual(from_env.host, "filehost")
        self.assertEqual(from_env.port, 9000)
        self.assertEqual(from_env.timeout, 2.5)

    def test_default_app_json_is_read(self):
        with workdir() as tmp:
            write_config(tmp, "app.json", {"port": 7777})
            config = main([], {})
        self.assertEqual(config.port, 7777)

    def test_cli_config_flag_beats_the_environment(self):
        with workdir() as tmp:
            first = write_config(tmp, "first.json", {"port": 9001})
            second = write_config(tmp, "second.json", {"port": 9002})
            config = main(["--config", second], {"APP_CONFIG": first})
        self.assertEqual(config.port, 9002)

    def test_unknown_keys_are_ignored(self):
        with workdir() as tmp:
            path = write_config(tmp, "settings.json", {"host": "filehost", "nonsense": [1, 2]})
            config = main([], {"APP_CONFIG": path, "APP_UNRELATED": "whatever"})
        self.assertEqual(config.host, "filehost")

    def test_calls_do_not_leak_into_each_other(self):
        with workdir():
            first = main([], {"APP_PORT": "9000", "APP_DEBUG": "1"})
            second = main([], {})
        self.assertEqual(first.port, 9000)
        self.assertIs(first.debug, True)
        self.assertEqual(second.port, 8080)
        self.assertIs(second.debug, False)


class HiddenCoercion(unittest.TestCase):
    def test_environment_integers_and_floats(self):
        with workdir():
            config = main([], {"APP_PORT": "9090", "APP_TIMEOUT": "2.5"})
            whole = main([], {"APP_TIMEOUT": "3"})
        self.assertEqual(config.port, 9090)
        self.assertIs(type(config.port), int)
        self.assertEqual(config.timeout, 2.5)
        self.assertEqual(whole.timeout, 3.0)
        self.assertIs(type(whole.timeout), float)

    def test_environment_booleans(self):
        with workdir():
            for word in ("1", "true", "TRUE", "yes", "on"):
                self.assertIs(main([], {"APP_DEBUG": word}).debug, True, word)
            for word in ("0", "false", "False", "no", "off"):
                self.assertIs(main([], {"APP_DEBUG": word}).debug, False, word)

    def test_debug_flags(self):
        with workdir():
            self.assertIs(main(["--debug"], {}).debug, True)
            self.assertIs(main(["--no-debug"], {"APP_DEBUG": "1"}).debug, False)
            self.assertIs(main(["--debug"], {"APP_DEBUG": "0"}).debug, True)

    def test_cli_numbers(self):
        with workdir():
            config = main(["--port", "9000", "--timeout", "1.5"], {})
            whole = main(["--timeout", "2"], {})
        self.assertEqual(config.port, 9000)
        self.assertIs(type(config.port), int)
        self.assertEqual(config.timeout, 1.5)
        self.assertEqual(whole.timeout, 2.0)
        self.assertIs(type(whole.timeout), float)

    def test_file_numbers_keep_their_types(self):
        with workdir() as tmp:
            path = write_config(tmp, "settings.json", {"port": 9000, "timeout": 5})
            config = main([], {"APP_CONFIG": path})
        self.assertEqual(config.port, 9000)
        self.assertIs(type(config.port), int)
        self.assertEqual(config.timeout, 5.0)
        self.assertIs(type(config.timeout), float)


class HiddenErrors(unittest.TestCase):
    def assertConfigError(self, needle, argv, env):
        with workdir() as tmp:
            environ = dict(env)
            config_path = environ.get("APP_CONFIG")
            if config_path == "TMP":
                environ["APP_CONFIG"] = write_config(tmp, "settings.json", self.payload)
            with self.assertRaises(ConfigError) as caught:
                main(argv, environ)
        self.assertIn(needle, str(caught.exception))
        return caught.exception

    payload = {}

    def test_bad_environment_integer(self):
        self.assertConfigError("port", [], {"APP_PORT": "abc"})
        self.assertConfigError("port", [], {"APP_PORT": ""})

    def test_bad_environment_boolean(self):
        self.assertConfigError("debug", [], {"APP_DEBUG": "maybe"})

    def test_bad_environment_float(self):
        self.assertConfigError("timeout", [], {"APP_TIMEOUT": "soon"})

    def test_bad_cli_integer(self):
        self.assertConfigError("port", ["--port", "abc"], {})

    def test_port_out_of_range(self):
        self.assertConfigError("port", ["--port", "0"], {})
        self.assertConfigError("port", [], {"APP_PORT": "70000"})

    def test_timeout_must_be_positive(self):
        self.assertConfigError("timeout", ["--timeout", "0"], {})
        self.assertConfigError("timeout", [], {"APP_TIMEOUT": "-1"})

    def test_log_level_is_checked(self):
        self.assertConfigError("log_level", ["--log-level", "verbose"], {})
        self.payload = {"log_level": 3}
        try:
            self.assertConfigError("log_level", [], {"APP_CONFIG": "TMP"})
        finally:
            self.payload = {}

    def test_file_values_must_be_typed(self):
        cases = [
            ({"port": "9090"}, "port"),
            ({"port": True}, "port"),
            ({"debug": "true"}, "debug"),
            ({"timeout": "5"}, "timeout"),
        ]
        for payload, needle in cases:
            self.payload = payload
            try:
                self.assertConfigError(needle, [], {"APP_CONFIG": "TMP"})
            finally:
                self.payload = {}

    def test_missing_explicit_config_file(self):
        with workdir() as tmp:
            missing = os.path.join(tmp, "missing.json")
            with self.assertRaises(ConfigError):
                main([], {"APP_CONFIG": missing})
            with self.assertRaises(ConfigError):
                main(["--config", missing], {})

    def test_broken_json_and_non_object(self):
        with workdir() as tmp:
            broken = os.path.join(tmp, "broken.json")
            with open(broken, "w", encoding="utf-8") as handle:
                handle.write("{")
            with self.assertRaises(ConfigError):
                main([], {"APP_CONFIG": broken})
            listed = write_config(tmp, "list.json", [1, 2])
            with self.assertRaises(ConfigError):
                main([], {"APP_CONFIG": listed})


if __name__ == "__main__":
    unittest.main()
