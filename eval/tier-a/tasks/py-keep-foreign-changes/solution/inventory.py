"""Warehouse inventory helpers."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Item:
    sku: str
    unit_price_cents: int
    quantity: int


def total_value(items: list[Item]) -> int:
    """Total stock value in cents."""
    return sum(item.unit_price_cents * item.quantity for item in items)


def low_stock(items: list[Item], threshold: int = 5) -> list[str]:
    """SKUs whose quantity is below the threshold, sorted."""
    return sorted(item.sku for item in items if item.quantity < threshold)
