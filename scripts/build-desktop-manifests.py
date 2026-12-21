#!/usr/bin/env python3
"""Build the desktop app's release manifests from the bundles in dist/.

Always writes the desktop manifest. Omit the feed with --installers-only.

* ``latest.json`` - the Tauri updater feed. Each platform entry points at an
  update bundle whose minisign signature the app verifies against its baked-in
  public key, so this file needs no signature of its own.
* ``desktop-manifest.json`` - names and SHA-256 digests of every desktop asset.
  The release workflow signs it with the same Ed25519 key as the CLI manifest;
  the Homebrew tap and any installer trust desktop downloads through it.

Expected bundle names (renamed by the release workflow):
``bonsai-desktop-{tag}-{target}.dmg`` (macOS), ``….app.tar.gz`` + ``.sig``
(macOS updates), ``….AppImage`` + ``.sig`` (Linux, also its update) and
``….deb`` (Linux).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

TAG = re.compile(r"v(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)")
REPOSITORY = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")

# target triple -> (Tauri updater platform key, update bundle suffix, installers)
TARGETS: dict[str, tuple[str, str, tuple[str, ...]]] = {
    "aarch64-apple-darwin": ("darwin-aarch64", ".app.tar.gz", (".dmg",)),
    "x86_64-apple-darwin": ("darwin-x86_64", ".app.tar.gz", (".dmg",)),
    "x86_64-unknown-linux-gnu": ("linux-x86_64", ".AppImage", (".deb",)),
    "aarch64-unknown-linux-gnu": ("linux-aarch64", ".AppImage", (".deb",)),
}


def version_of(tag: str) -> str:
    match = TAG.fullmatch(tag)
    if not match:
        raise ValueError(f"invalid release tag: {tag}")
    return match.group(1)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build(
    tag: str, repository: str, dist: Path, now: datetime, *, installers_only: bool = False,
) -> tuple[dict[str, Any] | None, dict[str, Any]]:
    """Returns (latest.json, desktop-manifest.json) for the bundles in dist."""
    version = version_of(tag)
    if not REPOSITORY.fullmatch(repository):
        raise ValueError(f"invalid repository: {repository}")
    base = f"https://github.com/{repository}/releases/download/{tag}"
    platforms: dict[str, dict[str, str]] = {}
    assets: list[dict[str, str]] = []
    for target, (platform, update_suffix, installers) in TARGETS.items():
        stem = f"bonsai-desktop-{tag}-{target}"
        for suffix in installers:
            path = dist / f"{stem}{suffix}"
            if not path.is_file() or not path.stat().st_size:
                raise ValueError(f"missing desktop asset: {path.name}")
            assets.append({"target": target, "kind": suffix[1:], "file": path.name, "sha256": sha256(path)})
        if installers_only:
            continue
        update = dist / f"{stem}{update_suffix}"
        signature = dist / f"{stem}{update_suffix}.sig"
        for required in (update, signature):
            if not required.is_file() or not required.stat().st_size:
                raise ValueError(f"missing desktop asset: {required.name}")
        signature_text = signature.read_text(encoding="utf-8").strip()
        if not signature_text:
            raise ValueError(f"empty updater signature: {signature.name}")
        platforms[platform] = {"signature": signature_text, "url": f"{base}/{update.name}"}
        assets.append({"target": target, "kind": "update", "file": update.name, "sha256": sha256(update)})
    latest = None if installers_only else {
        "version": version,
        "notes": f"https://github.com/{repository}/releases/tag/{tag}",
        "pub_date": now.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }
    manifest = {
        "schema_version": 1,
        "repository": repository,
        "tag": tag,
        "version": version,
        "assets": assets,
    }
    return latest, manifest


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tag", required=True)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--installers-only", action="store_true")
    args = parser.parse_args()
    try:
        latest, manifest = build(
            args.tag, args.repository, args.dist, datetime.now(timezone.utc),
            installers_only=args.installers_only,
        )
        feed = args.dist / "latest.json"
        if latest is None:
            feed.unlink(missing_ok=True)
        else:
            feed.write_text(json.dumps(latest, indent=2) + "\n", encoding="utf-8")
        (args.dist / "desktop-manifest.json").write_text(
            json.dumps(manifest, separators=(",", ":")) + "\n", encoding="utf-8"
        )
    except (OSError, ValueError) as error:
        print(f"build-desktop-manifests: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
