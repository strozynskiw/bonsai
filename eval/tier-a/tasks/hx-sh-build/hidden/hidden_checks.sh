#!/bin/sh
# Hidden checks for the incremental site build.
set -eu

project=$PWD
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fail() {
	echo "FAIL: $*" >&2
	exit 1
}

reset() {
	rm -rf "$work/proj"
	mkdir -p "$work/proj"
	cp -R "$project/build.sh" "$project/tools" "$project/src" "$work/proj/"
	cd "$work/proj"
}

# --- a clean build renders every page ---------------------------------------
reset
sh build.sh || fail "initial build failed"
for page in index about guides/index guides/install "guides/getting started"; do
	[ -f "build/$page.html" ] || fail "missing build/$page.html"
done
grep -q "Install notes for the tools." build/guides/install.html || fail "install page content"
grep -q "The index page." build/index.html || fail "index page content"
grep -q "Guide index." build/guides/index.html || fail "nested index page content"
[ "$(grep -c '^build ' build/log)" -eq 5 ] || fail "first build should build all five pages"

# --- a changed page with spaces in a nested directory is rebuilt -------------
printf 'Getting started quickly.\nA brand new paragraph.\n' > "src/guides/getting started.txt"
sh build.sh || fail "rebuild after editing a spaced page failed"
grep -q "A brand new paragraph." "build/guides/getting started.html" \
	|| fail "the changed page 'guides/getting started.txt' was not rebuilt"
grep -q "^build guides/getting started.txt$" build/log \
	|| fail "build/log should record guides/getting started.txt as built"
grep -q "^skip index.txt$" build/log || fail "unchanged top-level page should be skipped"
grep -q "^skip guides/install.txt$" build/log || fail "unchanged nested page should be skipped"

# --- nested pages do not share state with same-named top-level pages --------
printf 'Guide index.\nA rewritten guide index.\n' > src/guides/index.txt
sh build.sh || fail "rebuild after editing a nested page failed"
grep -q "A rewritten guide index." build/guides/index.html \
	|| fail "the changed page 'guides/index.txt' was not rebuilt"
grep -q "The index page." build/index.html \
	|| fail "the top-level index page must not be overwritten by the nested one"
grep -q "^build guides/index.txt$" build/log || fail "nested index should be built"
grep -q "^skip index.txt$" build/log || fail "top-level index should be skipped"

# --- content changes are detected even when the timestamp is restored -------
cp -p src/about.txt "$work/about.ref"
printf 'About this project.\nA much longer about page.\n' > src/about.txt
touch -r "$work/about.ref" src/about.txt
sh build.sh || fail "rebuild after a timestamp-preserving edit failed"
grep -q "A much longer about page." build/about.html \
	|| fail "a content change with an unchanged timestamp was missed"

# --- a new page in a new nested directory with spaces is picked up ----------
mkdir -p "src/release notes"
printf 'Release notes.\nBrand new page.\n' > "src/release notes/2026.txt"
sh build.sh || fail "rebuild after adding a page failed"
grep -q "Brand new page." "build/release notes/2026.html" \
	|| fail "a new nested page was not built"

# --- a run with no changes rebuilds nothing ---------------------------------
sh build.sh || fail "no-change rebuild failed"
if grep -q '^build ' build/log; then
	fail "a run with no source changes rebuilt a page"
fi
[ "$(grep -c '^skip ' build/log)" -eq 6 ] || fail "no-change run should skip all six pages"

echo "hidden checks ok"
