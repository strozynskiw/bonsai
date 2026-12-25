"""The forecast report."""


def forecast(orders, limit=1000):
    """Totals per customer_ref, at least `limit`."""
    totals = {}
    for order in orders:
        customer_ref = order.customer_ref
        totals[customer_ref] = totals.get(customer_ref, 0) + order.total
    return [
        f"{customer_ref}: {total}" for customer_ref, total in sorted(totals.items()) if total >= limit
    ]
