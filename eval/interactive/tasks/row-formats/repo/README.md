# Row import

The importer loads a module by name and calls `decode(text: str) -> list`.
All decoders accept empty input (return an empty list) and preserve row
order. Use Python 3.11 or newer. Run `python3 -B smoke.py` from this folder.

Add the missing modules next to `smoke.py`.

* `ndrows.py` reads one JSON value per line, including scalars. Skip blank
  lines. Invalid JSON raises ValueError.
* `semicolon.py` reads semicolon-separated records. Return lists of strings.
  Support CSV double-quoting, doubled quotes and embedded newlines.
  Skip empty records, keep empty fields. There is no header.
* `assignments.py` returns (key, value) tuples. Skip blank lines and lines
  whose first non-space character is #. Split at the first = and strip
  both sides. Preserve repeated keys. Missing = or empty key raises ValueError.
* `queryrows.py` treats the input as one URL query string, optionally
  starting with a question mark. Return (key, value) tuples. Decode percent
  escapes as UTF-8 and plus as space. Keep blank values and repeated keys.
