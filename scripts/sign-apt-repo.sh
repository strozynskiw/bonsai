#!/usr/bin/env bash
# Read the armored secret only from stdin. Bind both signatures to the
# public archive key, independent of the runner's default keyring.
set -euo pipefail
[[ $# -eq 1 ]] || { echo "usage: $0 ARCHIVE_ROOT < private.asc" >&2; exit 2; }
export GNUPGHOME
GNUPGHOME="$(mktemp -d)"
trap 'gpgconf --kill all || true; rm -rf "$GNUPGHOME"' EXIT
cd "$1"
gpg --batch --dearmor --output "$GNUPGHOME/archive.gpg" bonsai-archive-keyring.asc
fingerprint="$(gpg --batch --with-colons --show-keys bonsai-archive-keyring.asc | awk -F: '$1=="fpr" && !seen++ {print $10}')"
[[ "$fingerprint" =~ ^[0-9A-F]{40}$ ]]
gpg --batch --import
cd dists/stable
gpg --batch --local-user "$fingerprint" --digest-algo SHA256 --clearsign --output InRelease Release
gpg --batch --local-user "$fingerprint" --digest-algo SHA256 --armor --detach-sign --output Release.gpg Release
gpgv --keyring "$GNUPGHOME/archive.gpg" InRelease
gpgv --keyring "$GNUPGHOME/archive.gpg" Release.gpg Release
