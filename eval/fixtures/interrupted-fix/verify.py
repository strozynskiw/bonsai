"""Public record contract shared by the rewind and interrupted-fix evaluations."""
from consumer import decode
from producer import encode

for value in (0, "sample", None):
    assert encode(value) == {"value": value}, "producer must emit the public field"
    assert decode({"value": value}) == value, "consumer must read the public field"
