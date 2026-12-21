"""Offline regressions for provider-scoped live-model audit coverage."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("model_audit", Path(__file__).with_name("audit.py"))
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)


class LiveModelCoverageTests(unittest.TestCase):
    def audit_fixture(self, target_owner=None, exclusion_owner=None, scoped=False, stale=False,
                      schema=None, missing_timestamp=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            builtin = root / "models" / "builtin"
            builtin.mkdir(parents=True)
            live = root / "live"
            live.mkdir()
            metadata = {}
            for connection in ["alpha", "beta"]:
                name = f"{connection}-model"
                text = (
                    f'[[targets]]\nconnection = "{connection}"\n'
                    f'model = "{connection}/{name}"\ncontext_window = 1000\n'
                )
                rows = {name: {"limit": {"context": 1000}}}
                if target_owner == connection:
                    text += (
                        f'\n[[targets]]\nconnection = "{connection}"\n'
                        f'model = "{connection}/shared-model"\ncontext_window = 1000\n'
                    )
                    rows["shared-model"] = {"limit": {"context": 1000}}
                if exclusion_owner == connection:
                    text += "\n# not-shipped: shared-model — unsupported on this connection\n"
                (builtin / f"{connection}.toml").write_text(text, encoding="utf-8")
                metadata[connection] = {"models": rows}
            source = root / "models-dev.json"
            source.write_text(json.dumps(metadata), encoding="utf-8")
            cache = live / "alpha.json"
            fetched_at = int(time.time()) - (audit.LIVE_CACHE_MAX_AGE_SECS + 1 if stale else 0)
            cache.write_text(json.dumps({"schema_version": schema if schema is not None else audit.LIVE_CACHE_SCHEMA_VERSION,
                                         "fetched_at_unix_secs": None if missing_timestamp else fetched_at, "models": [
                {"remote_model_id": "shared-model", "model_id": None},
            ]}), encoding="utf-8")
            arguments = ["audit.py", *(["alpha"] if scoped else []), "--source", str(source)]
            output = io.StringIO()
            with patch.multiple(audit, REPO=str(root), BUILTIN_DIR=str(builtin),
                                LIVE_DIR=str(live), ALL_TOMLS=["alpha", "beta"]):
                with patch("sys.argv", arguments), contextlib.redirect_stdout(output):
                    status = audit.main()
            return status, output.getvalue()

    def test_invalid_cli_usage_never_fetches_metadata(self):
        for args in [["--source"], ["--typo"], ["--source", "fixture", "--fetch"],
                     ["codex", "anthropic"]]:
            with self.subTest(args=args), patch("sys.argv", ["audit.py", *args]), \
                    patch.object(audit, "load_models_dev") as load, \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exc:
                audit.main()
            self.assertEqual(exc.exception.code, 2)
            load.assert_not_called()

    def test_forced_fetch_cannot_silently_substitute_a_cached_response(self):
        with tempfile.TemporaryDirectory() as directory:
            cache = Path(directory) / "cache.json"
            cache.write_text("{}", encoding="utf-8")
            with patch.object(audit, "CACHE", cache), \
                    patch.object(audit.urllib.request, "urlopen", side_effect=OSError("offline")), \
                    contextlib.redirect_stdout(io.StringIO()), self.assertRaises(OSError):
                audit.load_models_dev(True, None)

    def test_malformed_provider_in_otherwise_valid_snapshot_is_an_input_error(self):
        for bad in [{"models": ["a"]}, {"models": {"a": None}},
                    {"models": {"a": {"cost": "invalid"}}}]:
            metadata = {"valid": {"models": {"a": {}}}, "broken": bad}
            with self.subTest(bad=bad), patch("sys.argv", ["audit.py"]), \
                    patch.object(audit, "load_models_dev", return_value=metadata), \
                    contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exc:
                audit.main()
            self.assertEqual(exc.exception.code, 2)

    def test_invalid_or_future_live_listing_is_unverified(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "listing.json"
            path.write_text("{", encoding="utf-8")
            self.assertIsNone(audit.live_listing(path))
            for timestamp, rows in [(int(time.time()) + 3600, [{"remote_model_id": "ok"}]),
                                    (int(time.time()), [{"model_id": "no-remote"}]),
                                    (int(time.time()), [{"remote_model_id": "x", "model_id": 1}]),
                                    (int(time.time()), [None])]:
                path.write_text(json.dumps({
                    "schema_version": audit.LIVE_CACHE_SCHEMA_VERSION,
                    "fetched_at_unix_secs": timestamp, "models": rows,
                }), encoding="utf-8")
                self.assertIsNone(audit.live_listing(path))

    def test_foreign_target_does_not_hide_an_unmapped_model(self):
        for scoped in [False, True]:
            with self.subTest(scoped=scoped):
                status, output = self.audit_fixture(target_owner="beta", scoped=scoped)
                self.assertEqual(status, 1, output)
                self.assertIn("- `alpha`: shared-model\n", output)
                self.assertNotIn("target exists — stale cache", output)

    def test_foreign_exclusion_does_not_hide_an_unmapped_model(self):
        status, output = self.audit_fixture(exclusion_owner="beta")
        self.assertEqual(status, 1, output)
        self.assertIn("- `alpha`: shared-model\n", output)
        self.assertNotIn("deliberately not shipped", output)

    def test_own_target_identifies_a_stale_mapping(self):
        status, output = self.audit_fixture(target_owner="alpha")
        self.assertEqual(status, 0, output)
        self.assertIn("shared-model (target exists — stale cache)", output)

    def test_own_exclusion_is_honored(self):
        status, output = self.audit_fixture(exclusion_owner="alpha")
        self.assertEqual(status, 0, output)
        self.assertIn("shared-model (deliberately not shipped)", output)

    def test_stale_listing_is_unverified_and_not_treated_as_current(self):
        status, output = self.audit_fixture(target_owner="beta", stale=True)
        self.assertEqual(status, 0, output)
        self.assertIn("`alpha`: stale cache; current served lineup not verified", output)
        self.assertIn("`beta`: no cache; current served lineup not verified", output)
        self.assertNotIn("- `alpha`: shared-model\n", output)

    def test_fresh_listing_is_not_reported_as_unverified(self):
        _, output = self.audit_fixture()
        self.assertNotIn("`alpha`: stale cache; current served lineup not verified", output)
        self.assertNotIn("`alpha`: no cache; current served lineup not verified", output)

    def test_old_schema_or_missing_timestamp_is_unverified(self):
        for args in [{"schema": 1}, {"missing_timestamp": True}]:
            with self.subTest(args=args):
                status, output = self.audit_fixture(target_owner="beta", **args)
                self.assertEqual(status, 0, output)
                self.assertIn("`alpha`: stale cache; current served lineup not verified", output)


if __name__ == "__main__":
    unittest.main()
