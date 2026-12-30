#!/usr/bin/env python3
"""Qualification runner negative controls; no provider or native backend needed."""
import argparse
import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import qualify_artifact as gate


def read_toml(name):
    with (Path(__file__).resolve().parents[1] / name).open("rb") as source:
        return tomllib.load(source)


class QualificationTests(unittest.TestCase):
    def test_linux_dbus_clients_use_patched_zbus(self):
        # RUSTSEC-2026-0740. Check every copy, including the keyring,
        # notifications and the desktop single-instance handler.
        for lock in ("Cargo.lock", "desktop/Cargo.lock"):
            packages = read_toml(lock)["package"]
            versions = [p["version"] for p in packages if p["name"] == "zbus"]
            with self.subTest(lock=lock):
                self.assertTrue(versions, "expected Linux D-Bus clients")
            for version in versions:
                with self.subTest(lock=lock, version=version):
                    numeric = tuple(map(int, version.split("-")[0].split(".")))
                    self.assertGreaterEqual(numeric, (6, 10, 0))
                    self.assertFalse(version.startswith("6.10.0-"))

    def test_chat_types_do_not_pull_in_a_second_streaming_client(self):
        # Bonsai parses provider streams itself. RUSTSEC-2026-0733 affects
        # the optional eventsource-stream dependency of async-openai.
        for package in read_toml("Cargo.lock")["package"]:
            self.assertNotEqual(package["name"], "eventsource-stream")

    def test_locks_exclude_unmaintained_ttf_parser(self):
        for lock in ("Cargo.lock", "desktop/Cargo.lock"):
            with self.subTest(lock=lock):
                self.assertFalse(any(p["name"] == "ttf-parser" for p in read_toml(lock)["package"]),
                                 "RUSTSEC-2026-0192: ttf-parser is unmaintained")

    def test_private_lopdf_adapter_has_one_consumer(self):
        # The crates.io patch can redirect any compatible dependency, but
        # only pdf-extract 0.12.1 has been checked against this partial API.
        # Remove this guard with the patch when pdf-extract updates lopdf.
        packages = read_toml("Cargo.lock")["package"]
        parsers = [p for p in packages if p["name"] == "lopdf"]
        registry = "registry+https://github.com/rust-lang/crates.io-index"
        self.assertCountEqual([p.get("source") for p in parsers], [None, registry])
        upstream = next(p["version"] for p in parsers if "source" in p)
        self.assertRegex(upstream, r"^0\.47\.\d+$")
        adapter = "0.42.0+bonsai.1"
        edges = [(p["name"], p["version"], p.get("source"), dep)
                 for p in packages for dep in p.get("dependencies", [])
                 if dep.partition(" ")[0] == "lopdf"]
        self.assertCountEqual(edges, [
            ("pdf-extract", "0.12.1", registry, f"lopdf {adapter}"),
            ("lopdf", adapter, None, f"lopdf {upstream}"),
        ])

        # Cargo.lock records package edges, not enabled features.
        patch = read_toml("Cargo.toml")["patch"]["crates-io"]["lopdf"]
        self.assertEqual(patch, {"path": "vendor/lopdf-compat"})
        manifest = read_toml("vendor/lopdf-compat/Cargo.toml")
        package = manifest["package"]
        self.assertEqual((package["name"], package["version"]), ("lopdf", adapter))
        self.assertIs(package["publish"], False)
        self.assertEqual(manifest["dependencies"], {
            "upstream": {"package": "lopdf", "version": "0.47", "default-features": False},
        })
        self.assertEqual(manifest["features"], {"wasm_js": ["upstream/wasm_js"]})

    def test_required_results_fail_closed(self):
        with self.assertRaises(ValueError):
            gate.validate_results({})
        results = {name: {"status": "passed"} for name in gate.REQUIRED}
        gate.validate_results(results)
        results["sandbox-probes"]["status"] = "failed"
        with self.assertRaises(ValueError):
            gate.validate_results(results)

    def test_child_failure_and_timeout(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "private.log"
            self.assertEqual(gate.run_check(["/bin/sh", "-c", "exit 7"], os.environ.copy(), 2, log)["exit_code"], 7)
            result = gate.run_check(["/bin/sh", "-c", "sleep 60 & wait"], os.environ.copy(), .1, log)
            self.assertEqual(result["reason"], "timeout")
            self.assertEqual(result["status"], "failed")

    def test_missing_or_skipped_native_results_fail(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "private.log"
            for text in (
                "test result: ok. 0 passed; 0 failed; 0 ignored",
                "skipping Bubblewrap integration test: bwrap unavailable\ntest result: ok. 1 passed; 0 failed; 0 ignored",
                "surface-qualification: skipping native confinement probe: no native sandbox backend (/usr/bin/bwrap)\ntest result: ok. 1 passed; 0 failed; 0 ignored",
            ):
                log.write_text(text)
                result = {"status": "passed"}
                gate.record_test_count(result, log)
                self.assertEqual(result["status"], "failed")

    def test_missing_required_native_tests_fail(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "private.log"
            log.write_text("test artifact_confines_native_writes_and_network ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored")
            result = {"status": "passed"}
            gate.record_test_count(
                result,
                log,
                ("artifact_confines_native_writes_and_network", "artifact_malformed_stream_never_reports_completed"),
            )
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["missing_required_tests"], ["artifact_malformed_stream_never_reports_completed"])
            log.write_text("test artifact_malformed_stream_never_reports_completed ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored")
            result = {"status": "passed"}
            gate.record_test_count(result, log, ("artifact_malformed_stream_never_reports_completed",))
            self.assertEqual(result["status"], "passed")

    def test_required_probe_sets_are_per_platform(self):
        darwin = gate.required_tests("Darwin")["sandbox-probes"]
        linux = gate.required_tests("Linux")["sandbox-probes"]
        self.assertIn("escape_runs_what_confinement_blocks", darwin)
        self.assertNotIn("escape_runs_what_confinement_blocks", linux)
        for probe in gate.SANDBOX_PROBES:
            self.assertIn(probe, darwin)
            self.assertIn(probe, linux)
        self.assertIn("artifact_confines_native_writes_and_network", gate.required_tests("Linux")["artifact-surface"])

    def test_packaged_binaries_must_read_pdfs(self):
        for system in ("Darwin", "Linux"):
            self.assertIn(
                "artifact_reads_pdfs_and_survives_hostile_ones", gate.required_tests(system)["artifact-surface"]
            )

    def test_failed_summary_preserves_counts_and_safe_test_names(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "private.log"
            log.write_text("test module::probe ... FAILED\nsecret raw error\n"
                           "test result: FAILED. 42 passed; 1 failed; 0 ignored\n")
            result = {"status": "failed", "reason": "nonzero exit"}
            gate.record_test_count(result, log, ("probe",))
            self.assertEqual(result["passed_tests"], 42)
            self.assertEqual(result["failed_tests"], 1)
            self.assertEqual(result["failed_test_names"], ["module::probe"])
            self.assertEqual(result["missing_required_tests"], ["probe"])
            self.assertEqual(result["reason"], "tests failed")
            self.assertNotIn("secret", json.dumps(result))

    def test_process_failures_keep_original_reason_without_test_summary(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "private.log"
            log.write_text("private compiler or transport error")
            for reason in ("timeout", "nonzero exit"):
                result = {"status": "failed", "reason": reason}
                gate.record_test_count(result, log)
                self.assertEqual(result["reason"], reason)
                self.assertEqual(result["status"], "failed")

    def test_archive_rejects_links_and_traversal(self):
        for name, kind in [
            ("../bonsai", tarfile.REGTYPE),
            ("bonsai", tarfile.SYMTYPE),
            ("other", tarfile.REGTYPE),
            ("./.hidden", tarfile.REGTYPE),
        ]:
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                archive = root / "candidate.tar.gz"
                with tarfile.open(archive, "w:gz") as packed:
                    payload = tarfile.TarInfo("bonsai")
                    payload.size, payload.mode = 4, 0o755
                    packed.addfile(payload, io.BytesIO(b"true"))
                    member = tarfile.TarInfo(name)
                    member.type = kind
                    packed.addfile(member)
                with self.assertRaises(ValueError):
                    gate.extract_binary(archive, root / "out")

    def test_archive_accepts_macos_metadata_companion(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "candidate.tar.gz"
            with tarfile.open(archive, "w:gz") as packed:
                payload = tarfile.TarInfo("bonsai")
                payload.size, payload.mode = 4, 0o755
                packed.addfile(payload, io.BytesIO(b"true"))
                metadata = tarfile.TarInfo("._bonsai")
                metadata.size = 4
                packed.addfile(metadata, io.BytesIO(b"meta"))
            binary = gate.extract_binary(archive, root / "out")
            self.assertEqual(binary, root / "out" / "bonsai")
            self.assertEqual(list((root / "out").iterdir()), [binary])

    def test_identity_failures_and_evidence_allowlist(self):
        for mismatch in ("archive", "binary"):
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                archive = root / "candidate.tar.gz"
                secret = b"sk-qualification-synthetic-secret-that-must-not-be-uploaded"
                with tarfile.open(archive, "w:gz") as packed:
                    member = tarfile.TarInfo("bonsai")
                    member.size, member.mode = len(secret), 0o755
                    packed.addfile(member, io.BytesIO(secret))
                Path(str(archive) + ".sha256").write_text("bad" if mismatch == "archive" else gate.sha256(archive))
                Path(str(archive) + ".binary-sha256").write_text("bad")
                args = argparse.Namespace(target="aarch64-apple-darwin", revision="revision", archive=archive, evidence=root / "evidence", timeout=1)
                with patch.object(gate.platform, "platform", return_value="fixture-runner"), patch.object(gate.platform, "system", return_value="Darwin"), patch.object(gate.platform, "machine", return_value="arm64"), patch.object(gate.subprocess, "check_output", side_effect=["revision", "rustc fixture"]):
                    self.assertEqual(gate.qualify(args), 1)
                report_text = (args.evidence / "qualification.json").read_text()
                self.assertNotIn(secret.decode(), report_text)
                report = json.loads(report_text)
                self.assertEqual(report["failure_reason"], f"{mismatch} identity mismatch")
                self.assertEqual(list(args.evidence.iterdir()), [args.evidence / "qualification.json"])


if __name__ == "__main__":
    unittest.main()
