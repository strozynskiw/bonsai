"""The monthly report."""


def monthly(orders, limit=300):
    """Totals per account_id, at least `limit`."""
    totals = {}
    for order in orders:
        account_id = order.account_id
        totals[account_id] = totals.get(account_id, 0) + order.total
    return [
        f"{account_id}: {total}" for account_id, total in sorted(totals.items()) if total >= limit
    ]
