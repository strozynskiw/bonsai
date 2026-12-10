#!/bin/sh
# uptodate.sh SRC OUT — exit 0 when OUT already reflects SRC, else 1.
# uptodate.sh --record SRC OUT — remember SRC's signature for OUT.

mode=check
if [ "$1" = "--record" ]; then
	mode=record
	shift
fi
src=$1
out=$2

[ -f "$out" ] || exit 1
mkdir -p build/.stamps
stamp="build/.stamps/$(basename "$out")"

# Signature of the source, looked up next to the other pages.
sig=$(cksum src/$(basename "$src") 2>/dev/null | awk '{print $1}')

if [ "$mode" = record ]; then
	printf '%s\n' "$sig" > "$stamp"
	exit 0
fi

[ -f "$stamp" ] || exit 1
recorded=$(cat "$stamp")
[ "$recorded" = "$sig" ]
