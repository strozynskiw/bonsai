from decimal import ROUND_HALF_UP, Decimal


def exact(value):
    return value if isinstance(value, Decimal) else Decimal(str(value))


def cents(value):
    """Round half up to whole cents."""
    return exact(value).quantize(Decimal("0.01"), ROUND_HALF_UP)


def show(value):
    return f"{cents(value):.2f}"
