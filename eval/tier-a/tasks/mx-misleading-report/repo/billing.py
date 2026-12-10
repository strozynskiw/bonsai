"""Order billing."""

from tax import tax_rate


def compute_total(subtotal_cents: int, state: str) -> int:
    """Return the total (subtotal + sales tax) in cents."""
    return round(subtotal_cents * (1 + tax_rate(state)))
