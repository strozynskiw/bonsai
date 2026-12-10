"""Sample invoices used by the formatter tests."""


INVOICE = {
    "number": "A-1024",
    "date": "2024-05-01",
    "customer": "Acme Corp",
    "tax_rate": 0.08,
    "items": [
        {"name": "Widget", "qty": 3, "unit_price": 4.5},
        {"name": "Gadget", "qty": 1, "unit_price": 19.99},
        {"name": "Doohickey Pro", "qty": 2, "unit_price": 12.0},
    ],
}

EMPTY_INVOICE = {
    "number": "B-0001",
    "date": "2024-06-02",
    "customer": "Nobody",
    "tax_rate": 0.0,
    "items": [],
}
