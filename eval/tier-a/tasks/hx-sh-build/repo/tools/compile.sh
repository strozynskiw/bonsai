#!/bin/sh
# compile.sh SRC OUT — render one page into OUT.
set -eu

src=$1
out=$2

{
	printf '<h1>%s</h1>\n' "$(basename "$src" .txt)"
	sed 's/^/  /' "$src"
} > "$out"
