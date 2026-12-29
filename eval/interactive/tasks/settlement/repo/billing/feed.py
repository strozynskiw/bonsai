def normalize(events):
    """Read the original sale-only integer feed."""
    result = []
    for event in events:
        if event.get("kind") != "sale" or not isinstance(event.get("cents"), int):
            raise ValueError("expected a sale in cents")
        result.append(dict(event))
    return result
