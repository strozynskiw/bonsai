#!/bin/sh
# Smoke test: a clean build renders every page, and a second run is quiet.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

cp -R "$root/src" "$tmp/src"
cp -R "$root/tools" "$tmp/tools"
cp "$root/build.sh" "$tmp/build.sh"
cd "$tmp"

sh build.sh

[ -f build/index.html ] || { echo "missing build/index.html"; exit 1; }
[ -f build/about.html ] || { echo "missing build/about.html"; exit 1; }
[ -f build/guides/install.html ] || { echo "missing build/guides/install.html"; exit 1; }
[ -f "build/guides/getting started.html" ] || { echo "missing spaced page"; exit 1; }

grep -q "Install notes for the tools." build/guides/install.html || { echo "install page not rendered"; exit 1; }
grep -q "The index page." build/index.html || { echo "index page not rendered"; exit 1; }

sh build.sh

if grep -q '^build ' build/log; then
	echo "second run rebuilt pages"
	exit 1
fi

echo "smoke ok"
