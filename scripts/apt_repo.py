#!/usr/bin/env python3
"""Build a static Debian archive from the two most recent signed Bonsai releases."""

import argparse
import base64
import datetime as dt
import email.utils
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


PUBLIC_KEY = Path(__file__).resolve().parents[1] / "packaging/bonsai-archive-keyring.asc"
ARCHES = {"amd64": "x86_64", "arm64": "aarch64"}
PACKAGES = ("bonsai-cli", "bonsai-desktop")
TAG = re.compile(r"v(\d+)\.(\d+)\.(\d+)")
BASE_URL = "https://docs.bonsaicode.ai/apt"


def run(*args, **kwargs):
    return subprocess.check_output(args, **kwargs)


def names(tag):
    return {f"{package}-{tag}-{cpu}-unknown-linux-gnu.deb": (package, arch)
            for arch, cpu in ARCHES.items() for package in PACKAGES}


def releases(entries):
    # Regular vX.Y.Z releases currently carry GitHub's prerelease flag.
    # An explicit -rc tag never enters the normal APT channel.
    candidates = []
    for entry in entries:
        tag = entry["tag_name"]
        match = TAG.fullmatch(tag)
        if entry["draft"] or not match:
            continue
        assets = {asset["name"] for asset in entry["assets"]}
        if not any(name.startswith(PACKAGES) and name.endswith(".deb") for name in assets):
            continue  # Older CLI archives predate the APT channel.
        candidates.append((tuple(map(int, match.groups())), tag, assets))
    if not candidates:
        raise ValueError("No published Bonsai releases with Debian packages")
    for _, tag, assets in sorted(candidates, reverse=True)[:2]:
        expected = set(names(tag)) | {"SHA256SUMS", "SHA256SUMS.sig"}
        if missing := expected - assets:
            raise ValueError(f"{tag} missing release assets: {sorted(missing)}")
        yield tag


def verify_release(directory, tag, public_key):
    # SHA256SUMS.sig is the raw Ed25519 signature from the release job.
    key = base64.b64decode(public_key, validate=True)
    if len(key) != 32:
        raise ValueError("Expected the Bonsai Ed25519 release public key")
    with tempfile.NamedTemporaryFile() as public:
        public.write(bytes.fromhex("302a300506032b6570032100") + key)
        public.flush()
        run("openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
            "-inkey", public.name, "-in", directory / "SHA256SUMS",
            "-sigfile", directory / "SHA256SUMS.sig")
    lines = (directory / "SHA256SUMS").read_text().splitlines()
    for filename in names(tag):
        digest = hashlib.sha256((directory / filename).read_bytes()).hexdigest()
        if lines.count(f"{digest}  {filename}") != 1:
            raise ValueError(f"Unverified package: {filename}")


def fetch(repo, public_key, output):
    pages = json.loads(run("gh", "api", "--paginate", "--slurp",
                           f"repos/{repo}/releases?per_page=100"))
    output.mkdir(parents=True, exist_ok=False)
    for tag in releases(entry for page in pages for entry in page):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            args = ["gh", "release", "download", tag, "--repo", repo, "--dir", tmp]
            for filename in [*names(tag), "SHA256SUMS", "SHA256SUMS.sig"]:
                args.extend(["--pattern", filename])
            run(*args)
            verify_release(directory, tag, public_key)
            for filename in names(tag):
                shutil.move(directory / filename, output / filename)
            print(f"Verified Debian packages for {tag}")


def sources(url, key):
    # APT 2.4+ supports a repository-specific key in a deb822 sources file.
    armor = "\n".join(" " + (line or ".") for line in key.read_text().splitlines())
    return (f"Types: deb\nURIs: {url}\nSuites: stable\nComponents: main\n"
            f"Architectures: {' '.join(ARCHES)}\nSigned-By:\n{armor}\n")


def build(packages, output, key, url):
    debs = sorted(packages.glob("*.deb"))
    if not debs:
        raise ValueError("Refusing to publish an empty archive")
    output.mkdir(parents=True, exist_ok=False)
    versions = set()
    for deb in debs:
        package, version, arch = [
            run("dpkg-deb", "-f", deb, field, text=True).strip()
            for field in ("Package", "Version", "Architecture")
        ]
        tag = "v" + version
        if not TAG.fullmatch(tag) or names(tag).get(deb.name) != (package, arch):
            raise ValueError(f"Unexpected package name, version or architecture: {deb.name}")
        versions.add(tag)
        pool = output / "pool/main" / arch
        pool.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(deb, pool / deb.name)
    if len(debs) != len(versions) * len(PACKAGES) * len(ARCHES):
        raise ValueError("Incomplete Bonsai package matrix")

    suite = output / "dists/stable"
    indexes = []
    for arch in ARCHES:
        folder = suite / f"main/binary-{arch}"
        folder.mkdir(parents=True)
        data = run("apt-ftparchive", "packages", f"pool/main/{arch}", cwd=output)
        for name, content in [("Packages", data), ("Packages.gz", gzip.compress(data, mtime=0))]:
            index = folder / name
            index.write_bytes(content)
            indexes.append(index)
    expires = dt.datetime.now(dt.timezone.utc) + dt.timedelta(days=30)
    fields = {
        "Origin": "Bonsai", "Label": "Bonsai", "Suite": "stable", "Codename": "stable",
        "Architectures": " ".join(ARCHES), "Components": "main", "Acquire-By-Hash": "yes",
    }
    options = []
    for name, value in fields.items():
        options.extend(["-o", f"APT::FTPArchive::Release::{name}={value}"])
    # Bookworm's apt-ftparchive silently drops a configured Valid-Until.
    release = run("apt-ftparchive", *options, "release", ".", cwd=suite, text=True)
    validity = email.utils.format_datetime(expires, usegmt=True)
    (suite / "Release").write_text(f"Valid-Until: {validity}\n{release}")
    for index in indexes:
        for algorithm in ("sha256", "sha512"):
            folder = index.parent / "by-hash" / algorithm.upper()
            folder.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(index, folder / hashlib.new(algorithm, index.read_bytes()).hexdigest())
    (output / "bonsai.sources").write_text(sources(url, key))
    shutil.copyfile(key, output / "bonsai-archive-keyring.asc")


def check(archive, key=PUBLIC_KEY, url=BASE_URL):
    """Ask APT to authenticate the staged files, using private lists and cache."""
    source = (archive / "bonsai.sources").read_text()
    if source != sources(url, key):
        raise ValueError("Unexpected Bonsai source or signing key")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        local = root / "bonsai.sources"
        local.write_text(source.replace(f"URIs: {url}", f"URIs: {archive.resolve().as_uri()}"))
        (root / "lists/partial").mkdir(parents=True)
        (root / "status").touch()
        # Avoid distribution-specific hooks that clear the host's apt cache.
        config = root / "apt.conf"
        (root / "empty").mkdir()
        config.write_text(f'Dir::Etc::parts "{root}/empty";\nDir::Etc::main "/dev/null";\n')
        env = dict(os.environ, APT_CONFIG=str(config))
        args = ["-o", f"Dir::Etc::sourcelist={local}", "-o", "Dir::Etc::sourceparts=-",
                "-o", f"Dir::State={root}", "-o", f"Dir::State::status={root / 'status'}",
                "-o", f"Dir::Cache={root}", "-o", "APT::Update::Error-Mode=any",
                "-o", "APT::Architectures::=amd64", "-o", "APT::Architectures::=arm64"]
        try:
            run("apt-get", *args, "update", env=env, text=True, stderr=subprocess.STDOUT)
        except subprocess.CalledProcessError as error:
            raise ValueError(f"APT rejected the staged repository:\n{error.output}") from error
        for arch in ARCHES:
            for package in PACKAGES:
                data = run("apt-cache", *args, "show", f"{package}:{arch}", text=True, env=env)
                files = {line.removeprefix("Filename: ") for line in data.splitlines()
                         if line.startswith("Filename: ")}
                expected = {p.relative_to(archive).as_posix()
                            for p in (archive / "pool/main" / arch).glob(f"{package}-*.deb")}
                if not files or files != expected:
                    raise ValueError(f"Incomplete APT index for {package}:{arch}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    download = commands.add_parser("fetch")
    download.add_argument("--repo", required=True)
    download.add_argument("--release-key", required=True)
    archive = commands.add_parser("build")
    archive.add_argument("--packages", required=True, type=Path)
    archive.add_argument("--archive-key", type=Path, default=PUBLIC_KEY)
    archive.add_argument("--url", default=BASE_URL)
    check_command = commands.add_parser("check")
    check_command.add_argument("archive", type=Path)
    for sub in (download, archive):
        sub.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    if args.command == "fetch":
        fetch(args.repo, args.release_key, args.output)
    elif args.command == "build":
        build(args.packages, args.output, args.archive_key, args.url)
    else:
        check(args.archive)


if __name__ == "__main__":
    main()
