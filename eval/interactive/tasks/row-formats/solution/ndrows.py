import json


def decode(text):
    return [json.loads(row) for row in text.splitlines() if row.strip()]
