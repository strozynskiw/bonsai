"""Sales tax rules."""


def sales_tax(price_cents: int, rate: float) -> int:
    """Return the tax owed on a price, rounded to the nearest cent."""
    return round(price_cents * rate)
