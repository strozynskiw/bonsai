"""Decode the current plain vendor feed."""
import json


def parse(format, text):
    lines = [line for line in text.splitlines() if line]
    if format == "jsonl":
        return [json.loads(line) for line in lines]
    if not lines:
        return []
    keys = lines[0].split(",")
    return [dict(zip(keys, line.split(","))) for line in lines[1:]]
