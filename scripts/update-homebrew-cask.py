#!/usr/bin/env python3
"""Write the bonsai-desktop Homebrew cask from a signed desktop manifest.

The caller verifies ``desktop-manifest.json`` against the release key first;
this script only validates its shape and renders ``Casks/bonsai-desktop.rb``.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any

REPOSITORY = "strozynskiw/bonsai"
ARCHES = {"aarch64-apple-darwin": "arm", "x86_64-apple-darwin": "intel"}
TAG = re.compile(r"v(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)")
SHA256 = re.compile(r"[0-9a-f]{64}")


def dmg_digests(manifest: dict[str, Any], tag: str) -> dict[str, str]:
    """Returns {"arm": sha256, "intel": sha256} for the two macOS disk images."""
    if manifest.get("schema_version") != 1:
        raise ValueError("desktop manifest schema_version must be 1")
    if manifest.get("repository") != REPOSITORY:
        raise ValueError(f"desktop manifest repository must be {REPOSITORY}")
    if manifest.get("tag") != tag or not TAG.fullmatch(tag):
        raise ValueError(f"desktop manifest tag must be {tag}")
    assets = manifest.get("assets")
    if not isinstance(assets, list):
        raise ValueError("desktop manifest must contain an assets array")
    digests: dict[str, str] = {}
    for asset in assets:
        if not isinstance(asset, dict) or asset.get("kind") != "dmg":
            continue
        target = asset.get("target")
        if target not in ARCHES:
            raise ValueError(f"unexpected dmg target: {target!r}")
        if asset.get("file") != f"bonsai-desktop-{tag}-{target}.dmg":
            raise ValueError(f"unexpected dmg name for {target}")
        digest = asset.get("sha256")
        if not isinstance(digest, str) or not SHA256.fullmatch(digest):
            raise ValueError(f"invalid sha256 for {target}")
        if ARCHES[target] in digests:
            raise ValueError(f"duplicate dmg for {target}")
        digests[ARCHES[target]] = digest
    missing = set(ARCHES.values()) - set(digests)
    if missing:
        raise ValueError(f"desktop manifest lacks dmg for: {', '.join(sorted(missing))}")
    return digests


def render(tag: str, digests: dict[str, str], *, auto_updates: bool = False) -> str:
    version = TAG.fullmatch(tag)
    if not version:
        raise ValueError(f"invalid release tag: {tag}")
    updates = "  auto_updates true\n" if auto_updates else ""
    return f'''cask "bonsai-desktop" do
  arch arm: "aarch64", intel: "x86_64"

  version "{version.group(1)}"
  sha256 arm:   "{digests["arm"]}",
         intel: "{digests["intel"]}"

  url "https://github.com/{REPOSITORY}/releases/download/v#{{version}}/bonsai-desktop-v#{{version}}-#{{arch}}-apple-darwin.dmg"
  name "Bonsai"
  desc "Desktop app for the bonsai coding agent"
  homepage "https://github.com/{REPOSITORY}"

{updates}  depends_on macos: ">= :ventura"

  app "Bonsai.app"

  zap trash: [
    "~/Library/Application Support/dev.bonsai.desktop",
    "~/Library/Caches/dev.bonsai.desktop",
    "~/Library/WebKit/dev.bonsai.desktop",
  ]
end
'''


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("tag")
    parser.add_argument("tap_checkout", type=Path)
    parser.add_argument("--manifest", type=Path, required=True)
    args = parser.parse_args()
    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
        digests = dmg_digests(manifest, args.tag)
        updates = {asset.get("target") for asset in manifest["assets"]
                   if isinstance(asset, dict) and asset.get("kind") == "update"}
        cask = render(args.tag, digests, auto_updates=set(ARCHES) <= updates)
        path = args.tap_checkout / "Casks" / "bonsai-desktop.rb"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(cask, encoding="utf-8")
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"update-homebrew-cask: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
