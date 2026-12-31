#!/usr/bin/env python3
"""Exercise the release signature and APT trust chain without changing the host."""
import base64
import hashlib
from pathlib import Path
import subprocess
import tempfile
import unittest

import apt_repo


HERE = Path(__file__).resolve().parent


def fixtures(directory, version):
    directory.mkdir(exist_ok=True)
    for name, (package, arch) in apt_repo.names("v" + version).items():
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "DEBIAN").mkdir()
            (root / "DEBIAN/control").write_text(
                f"Package: {package}\nArchitecture: {arch}\nVersion: {version}\n"
                "Maintainer: Test <test@example.org>\nDescription: fixture\n")
            files = ["bin/bonsai"] if package == "bonsai-cli" else [
                "bin/bonsai-desktop", "lib/bonsai-desktop/bonsai-agent"]
            for filename in files:
                path = root / "usr" / filename
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(version)
            apt_repo.run("dpkg-deb", "--root-owner-group", "--build", root, directory / name)


class AptTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.debs = self.root / "debs"

    def test_install_instructions_pin_the_published_source(self):
        source = apt_repo.sources(apt_repo.BASE_URL, apt_repo.PUBLIC_KEY)
        digest = hashlib.sha256(source.encode()).hexdigest()
        for path in ("docs/apt.md", "site/index.html"):
            page = (HERE.parent / path).read_text()
            self.assertIn(apt_repo.BASE_URL + "/bonsai.sources", page)
            self.assertIn(digest, page)
            for package in apt_repo.PACKAGES:
                self.assertIn(f"sudo apt install {package}", page)

    def test_selects_two_highest_versions_and_rejects_missing_artifacts(self):
        def release(tag):
            files = [*apt_repo.names(tag), "SHA256SUMS", "SHA256SUMS.sig"]
            return dict(tag_name=tag, draft=False, prerelease=True, assets=[dict(name=f) for f in files])

        entries = [release(t) for t in ("v1.2.3", "v1.9.9", "v1.10.0", "v1.11.0-rc.1")]
        entries[2]["prerelease"] = False
        entries.append(dict(release("v2.0.0"), draft=True))
        self.assertEqual(list(apt_repo.releases(entries)), ["v1.10.0", "v1.9.9"])
        entries[2]["assets"] = [asset for asset in entries[2]["assets"]
                                if not asset["name"].startswith("bonsai-cli-")]
        with self.assertRaisesRegex(ValueError, "missing release assets"):
            list(apt_repo.releases(entries))

    def test_signed_checksums_bind_all_four_files(self):
        fixtures(self.debs, "1.0.0")
        private = self.root / "key"
        apt_repo.run("openssl", "genpkey", "-algorithm", "Ed25519", "-out", private)
        public = apt_repo.run("openssl", "pkey", "-in", private, "-pubout", "-outform", "DER")
        key = base64.b64encode(public[-32:]).decode()
        sums = self.debs / "SHA256SUMS"
        sums.write_text("".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
                                for p in self.debs.glob("*.deb")))
        apt_repo.run("openssl", "pkeyutl", "-sign", "-rawin", "-inkey", private,
                     "-in", sums, "-out", self.debs / "SHA256SUMS.sig")
        apt_repo.verify_release(self.debs, "v1.0.0", key)
        next(self.debs.glob("*.deb")).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "Unverified package"):
            apt_repo.verify_release(self.debs, "v1.0.0", key)
        sums.write_text("changed")
        with self.assertRaises(subprocess.CalledProcessError):
            apt_repo.verify_release(self.debs, "v1.0.0", key)

    def test_rejects_partial_and_mislabeled_packages(self):
        fixtures(self.debs, "1.0.0")
        file = next(self.debs.glob("*.deb"))
        file.rename(self.root / "missing")
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            apt_repo.build(self.debs, self.root / "partial", apt_repo.PUBLIC_KEY, apt_repo.BASE_URL)
        (self.root / "missing").rename(self.debs / "other.deb")
        with self.assertRaisesRegex(ValueError, "Unexpected package"):
            apt_repo.build(self.debs, self.root / "bad", apt_repo.PUBLIC_KEY, apt_repo.BASE_URL)

    def test_apt_checks_signed_indexes_and_rejects_tampering(self):
        fixtures(self.debs, "1.0.0")
        fixtures(self.debs, "1.0.1")
        keyring = self.root / "gnupg"
        keyring.mkdir(mode=0o700)
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", keyring, "--kill", "all"])
        gpg = ["gpg", "--homedir", keyring, "--batch", "--armor"]
        apt_repo.run(*gpg, "--pinentry-mode", "loopback", "--passphrase", "",
                     "--quick-generate-key", "Bonsai fixture", "ed25519", "sign", "0")
        key = self.root / "test.asc"
        key.write_bytes(apt_repo.run(*gpg, "--export"))
        output = self.root / "archive"
        apt_repo.build(self.debs, output, key, output.as_uri())
        apt_repo.run(HERE / "sign-apt-repo.sh", output, input=apt_repo.run(*gpg, "--export-secret-keys"))
        release = output / "dists/stable/InRelease"
        self.assertIn("Valid-Until:", release.read_text())
        self.assertIn("Acquire-By-Hash: yes", release.read_text())
        apt_repo.check(output, key, output.as_uri())
        with self.assertRaisesRegex(ValueError, "Unexpected Bonsai source"):
            apt_repo.check(output, apt_repo.PUBLIC_KEY, output.as_uri())
        release.write_text(release.read_text().replace("Origin: Bonsai", "Origin: Other"))
        with self.assertRaisesRegex(ValueError, "APT rejected"):
            apt_repo.check(output, key, output.as_uri())


if __name__ == "__main__":
    unittest.main()
