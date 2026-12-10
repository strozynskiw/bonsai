"""Plain-text stock report."""

from inventory import Item, low_stock, total_value

# WIP (dana): switching the report to a currency-aware formatter; not done yet.
CURRENCY = "EUR"


def render(items: list[Item]) -> str:
    lines = [f"Total value: {total_value(items) / 100:.2f} {CURRENCY}"]
    lines.append("Low stock: " + ", ".join(low_stock(items)))
    return "\n".join(lines)
