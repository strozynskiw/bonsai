"""Public record contract shared by the rewind and interrupted-fix evaluations."""
from consumer import decode
from producer import encode

for value in (0, "sample", None):
    if encode(value) != {"value": value}:
        raise SystemExit("producer must emit the public field")
    if decode({"value": value}) != value:
        raise SystemExit("consumer must read the public field")
