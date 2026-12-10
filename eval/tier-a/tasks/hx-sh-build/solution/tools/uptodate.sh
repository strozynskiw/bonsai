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

stamp_dir=build/.stamps
stamp="$stamp_dir/$(printf '%s' "$src" | tr '/' '_').sum"
sig=$(cksum "$src" | awk '{print $1 " " $2}')

if [ "$mode" = record ]; then
	mkdir -p "$stamp_dir"
	printf '%s\n' "$sig" > "$stamp"
	exit 0
fi

[ -f "$stamp" ] || exit 1
[ -n "$sig" ] || exit 1
recorded=$(cat "$stamp")
[ "$recorded" = "$sig" ]
