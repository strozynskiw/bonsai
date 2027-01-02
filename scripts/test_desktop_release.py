#!/usr/bin/env python3
"""Tests for build-desktop-manifests.py and update-homebrew-cask.py."""

from __future__ import annotations

import importlib.util
import json
import re
import sys
import tempfile
import unittest
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).parent


def load(name: str, file: str):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


MANIFESTS = load("build_desktop_manifests", "build-desktop-manifests.py")
CASK = load("update_homebrew_cask", "update-homebrew-cask.py")
TAG = "v1.2.3"
NOW = datetime(2026, 1, 2, 3, 4, 5, tzinfo=timezone.utc)


def write_bundles(dist: Path, skip: str | None = None) -> None:
    for target, (_, update, installers) in MANIFESTS.TARGETS.items():
        stem = f"bonsai-desktop-{TAG}-{target}"
        for suffix in (update, *installers):
            if f"{stem}{suffix}" != skip:
                (dist / f"{stem}{suffix}").write_bytes(f"{target}{suffix}".encode())
        (dist / f"{stem}{update}.sig").write_text(f"sig-{target}\n", encoding="utf-8")


class DesktopManifestTests(unittest.TestCase):
    def test_published_site_is_self_contained_and_current(self) -> None:
        # The production host only publishes index.html, including on feature URLs.
        builder = load("build_site", "build_site.py")
        site = (HERE.parent / "site/index.html").read_text(encoding="utf-8")
        self.assertTrue(site == builder.build(), "Regenerate the site with python3 scripts/build_site.py")
        for ref in re.findall(r'(?:src|href)="([^"]+)"', site):
            self.assertTrue(ref == "./" or ref.startswith(("https://", "data:", "#", "?", "./#")), ref[:80])
        views = set(re.findall(r'<template data-feature="([^"]+)"', site))
        self.assertTrue(views)
        self.assertEqual(set(re.findall(r'href="\?feature=([^"]+)"', site)), views)

    def test_feature_navigation_reaches_every_page(self) -> None:
        site = (HERE.parent / "site/index.html").read_text(encoding="utf-8")
        pages = dict(re.findall(r'<template data-feature="([^"]+)">(.*?)</template>', site, re.S))
        home = site.split("<template ", 1)[0]
        links = re.compile(r'href="\?feature=([^"]+)"')
        groups = {
            "Your workspace": ["desktop-web", "sessions", "project-memory"],
            "Write &amp; review": ["models", "parallel-agents", "code-review"],
            "Rules &amp; tools": ["permissions", "custom-skills", "scripts-ci"],
        }
        directory = home.split('id="more-features"', 1)[1].split("</section>", 1)[0]
        for slug in ("project-memory", "desktop-web", "custom-skills", "scripts-ci"):
            self.assertIn(slug, links.findall(directory))
        for name, view in {"": home, **pages}.items():
            with self.subTest(page=name):
                menu = view.split('<details class="menu">', 1)[1].split("</details>", 1)[0]
                self.assertEqual(view.count('<nav id="features"'), 1)
                self.assertIn('<nav id="features"', menu)
                sections = re.findall(r'<h2>(.*?)</h2>(.*?)</section>', menu, re.S)
                self.assertEqual({title: links.findall(body) for title, body in sections}, groups)
                self.assertIn('href="./#more-features"' if name else 'href="#more-features"', menu)
                self.assertIn('href="https://docs.bonsaicode.ai/"', menu)
                self.assertCountEqual(links.findall(menu), pages.keys())
                current = re.findall(r'aria-current="page" href="\?feature=([^"]+)"', menu)
                self.assertEqual(current, [name] if name else [])
                self.assertIn('<a href="./" class="logo"', view)

    def test_site_offers_the_documented_standalone_installer_first(self) -> None:
        command = "curl -fsSL https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh | sh"
        site = (HERE.parent / "site/index.html").read_text(encoding="utf-8")
        self.assertIn(command, (HERE.parent / "README.md").read_text(encoding="utf-8"))
        cli = site.split('<section id="cli"', 1)[1].split("</section>", 1)[0]
        quick_start, alternatives = cli.split("<details>", 1)
        self.assertIn(f"<code>{command}</code>", quick_start)
        self.assertEqual(re.findall(r'data-copy="([^"]+)"', quick_start), [command])
        self.assertIn("<code>bonsai</code>", quick_start)
        self.assertIn('href="#desktop"', quick_start)
        self.assertIn("github.com/strozynskiw/bonsai/blob/master/install.sh", cli)
        methods = alternatives.split("</details>", 1)[0]
        for option in ("brew install", "cargo install", "sudo apt install", "install.ps1"):
            self.assertIn(option, methods)

    def test_site_displays_and_copies_a_working_cargo_fallback(self) -> None:
        # A release commit can exist before its tag is published. Keep the
        # default branch available until the website discovers a published tag.
        command = (
            "cargo install --git https://github.com/strozynskiw/bonsai.git "
            "--locked bonsai"
        )
        site = (HERE.parent / "site/index.html").read_text(encoding="utf-8")
        self.assertEqual(re.findall(r"<code>(cargo install [^<]+)</code>", site), [command])
        self.assertEqual(re.findall(r'data-copy="(cargo install [^"]+)"', site), [command])

    def test_download_links_cover_the_native_installer_matrix(self) -> None:
        site = (HERE.parent / "site/index.html").read_text(encoding="utf-8")
        suffixes = re.findall(r'data-suffix="([^"]+)"', site)
        expected = [target + suffix for target, (_, _, installers) in MANIFESTS.TARGETS.items()
                    for suffix in installers]
        self.assertCountEqual(suffixes, expected)

    def test_builds_updater_feed_and_signed_manifest_inputs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            write_bundles(dist)
            latest, manifest = MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW)

        self.assertEqual(latest["version"], "1.2.3")
        self.assertEqual(latest["pub_date"], "2026-01-02T03:04:05Z")
        self.assertEqual(
            set(latest["platforms"]),
            {"darwin-aarch64", "darwin-x86_64", "linux-x86_64", "linux-aarch64"},
        )
        mac = latest["platforms"]["darwin-aarch64"]
        self.assertEqual(mac["signature"], "sig-aarch64-apple-darwin")
        self.assertTrue(mac["url"].endswith(f"/{TAG}/bonsai-desktop-{TAG}-aarch64-apple-darwin.app.tar.gz"))
        self.assertTrue(latest["platforms"]["linux-x86_64"]["url"].endswith(".AppImage"))
        self.assertEqual(manifest["tag"], TAG)
        self.assertEqual(len(manifest["assets"]), 8)
        kinds = {(a["target"], a["kind"]) for a in manifest["assets"]}
        self.assertIn(("x86_64-apple-darwin", "dmg"), kinds)
        self.assertIn(("aarch64-unknown-linux-gnu", "deb"), kinds)

    def test_native_installers_can_ship_without_an_updater_key(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            for target, (_, _, installers) in MANIFESTS.TARGETS.items():
                for suffix in installers:
                    (dist / f"bonsai-desktop-{TAG}-{target}{suffix}").write_bytes(b"native")
            latest, manifest = MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW, installers_only=True)
            self.assertIsNone(latest)
            self.assertEqual(len(manifest["assets"]), 4)
            self.assertEqual({asset["kind"] for asset in manifest["assets"]}, {"deb", "dmg"})
            with self.assertRaisesRegex(ValueError, "missing desktop asset"):
                MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW)
            next(dist.glob("*.deb")).unlink()
            with self.assertRaisesRegex(ValueError, "missing desktop asset"):
                MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW, installers_only=True)

    def test_a_missing_bundle_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            write_bundles(dist, skip=f"bonsai-desktop-{TAG}-x86_64-apple-darwin.dmg")
            with self.assertRaisesRegex(ValueError, "missing desktop asset"):
                MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW)

    def test_rejects_bad_tags(self) -> None:
        with self.assertRaises(ValueError):
            MANIFESTS.version_of("1.2.3")


class CaskTests(unittest.TestCase):
    def manifest(self) -> dict:
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            write_bundles(dist)
            return MANIFESTS.build(TAG, "strozynskiw/bonsai", dist, NOW)[1]

    def test_renders_both_architectures(self) -> None:
        manifest = self.manifest()
        cask = CASK.render(TAG, CASK.dmg_digests(manifest, TAG))
        self.assertIn('version "1.2.3"', cask)
        self.assertIn('app "Bonsai.app"', cask)
        self.assertNotIn("brew install", cask)
        self.assertNotIn("auto_updates", cask)
        for asset in manifest["assets"]:
            if asset["kind"] == "dmg":
                self.assertIn(asset["sha256"], cask)

    def test_rejects_a_manifest_for_another_tag_or_repo(self) -> None:
        manifest = self.manifest()
        with self.assertRaises(ValueError):
            CASK.dmg_digests(manifest, "v9.9.9")
        with self.assertRaises(ValueError):
            CASK.dmg_digests({**manifest, "repository": "evil/bonsai"}, TAG)

    def test_rejects_missing_architecture(self) -> None:
        manifest = self.manifest()
        manifest["assets"] = [a for a in manifest["assets"] if a["target"] != "x86_64-apple-darwin"]
        with self.assertRaisesRegex(ValueError, "intel"):
            CASK.dmg_digests(manifest, TAG)

    def test_cli_writes_the_cask_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "desktop-manifest.json").write_text(json.dumps(self.manifest()), encoding="utf-8")
            sys.argv = ["x", TAG, str(root / "tap"), "--manifest", str(root / "desktop-manifest.json")]
            self.assertEqual(CASK.main(), 0)
            cask = root / "tap" / "Casks" / "bonsai-desktop.rb"
            self.assertIn("auto_updates true", cask.read_text())
            manifest = self.manifest()
            manifest["assets"] = [asset for asset in manifest["assets"]
                                  if asset["kind"] != "update"]
            (root / "desktop-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
            self.assertEqual(CASK.main(), 0)
            self.assertNotIn("auto_updates", cask.read_text())


if __name__ == "__main__":
    unittest.main()
