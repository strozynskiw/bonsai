"""The tax report."""


def tax(orders, limit=800):
    """Totals per customer_ref, at least `limit`."""
    totals = {}
    for order in orders:
        customer_ref = order.customer_ref
        totals[customer_ref] = totals.get(customer_ref, 0) + order.total
    return [
        f"{customer_ref}: {total}" for customer_ref, total in sorted(totals.items()) if total >= limit
    ]
