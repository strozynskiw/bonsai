"""Sales tax rates by US state."""

_RATES = {
    "CA": 0.0725,
    "NY": 0.08875,
    "TX": 0.0625,
}


def tax_rate(state: str) -> float:
    """Return the sales tax rate for a two-letter state code."""
    return _RATES.get(state, 0.0)
