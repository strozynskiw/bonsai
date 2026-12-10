#!/bin/sh
set -e

mkdir -p archive

for f in *.log; do
    [ -e "$f" ] || continue
    mv "$f" archive/
done

echo "done"
