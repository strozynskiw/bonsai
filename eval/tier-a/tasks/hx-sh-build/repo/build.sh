#!/bin/sh
# Render every page under src/ into build/.
set -eu

out_dir=build
log=$out_dir/log

mkdir -p "$out_dir"
: > "$log"

find src -type f -name '*.txt' | sort | while IFS= read -r page; do
	rel=${page#src/}
	target="$out_dir/${rel%.txt}.html"
	mkdir -p "$(dirname "$target")"
	if sh tools/uptodate.sh "$page" "$target"; then
		printf 'skip %s\n' "$rel" >> "$log"
	else
		sh tools/compile.sh "$page" "$target"
		sh tools/uptodate.sh --record "$page" "$target"
		printf 'build %s\n' "$rel" >> "$log"
	fi
done
