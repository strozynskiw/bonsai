"""Decode a vendor feed, retaining one slot per bad record."""
import csv
from io import StringIO
import json
import re


def invalid_constant(_):
    raise ValueError()


def parse(format, text):
    text = text.removeprefix("\ufeff").replace("\r\n", "\n")
    if format == "jsonl":
        records = []
        for line in text.split("\n"):
            if not line.strip(" \t"):
                continue
            try:
                row = json.loads(line, parse_constant=invalid_constant)
            except ValueError:
                row = None
            records.append(row if isinstance(row, dict) else None)
        return records

    # strict=True still accepts quotes in an unquoted field.
    start = 0
    field = re.compile(r'(?:"(?:[^"]|"")*"|[^,"\n]*)(?:,|\n|\Z)')
    while start < len(text):
        found = field.match(text, start)
        if not found:
            raise ValueError("bad_csv")
        start = found.end()
    try:
        rows = [r for r in csv.reader(StringIO(text), strict=True) if r]
    except csv.Error:
        raise ValueError("bad_csv") from None
    names = rows[0] if rows else []
    required = {"id", "title", "priority", "status", "minutes"}
    if not required <= set(names) or "" in names or len(set(names)) != len(names):
        raise ValueError("bad_header")
    return [dict(zip(names, row)) if len(row) == len(names) else None for row in rows[1:]]
