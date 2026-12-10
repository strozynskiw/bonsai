"""Product catalog filtering."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Product:
    id: int
    name: str
    category: str
    price: float


def filter_products(products, category=None, max_price=None):
    result = []
    for p in products:
        if category is not None and p.category != category:
            continue
        if max_price is not None and p.price > max_price:
            continue
        result.append(p)
    return result

