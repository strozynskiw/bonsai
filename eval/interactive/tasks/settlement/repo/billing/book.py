def close(events):
    """Produce the nightly sales ledger."""
    return [
        {"id": e["id"], "merchant": e["merchant"], "gross": e["cents"], "refunded": 0}
        for e in events
    ]
