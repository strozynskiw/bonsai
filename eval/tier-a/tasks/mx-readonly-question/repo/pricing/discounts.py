"""Discount rules for orders."""


def apply_discount(price_cents: int, percent: int) -> int:
    """Reduce a price by `percent` percent, rounded to the nearest cent."""
    if percent < 0 or percent > 100:
        raise ValueError("percent must be between 0 and 100")
    discount = round(price_cents * percent / 100)
    return price_cents - discount
