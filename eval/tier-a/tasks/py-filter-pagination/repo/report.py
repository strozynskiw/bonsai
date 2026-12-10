"""Render a filtered catalog listing."""

from catalog import filter_products


def list_names(products, **kwargs) -> list[str]:
    return [p.name for p in filter_products(products, **kwargs)]

