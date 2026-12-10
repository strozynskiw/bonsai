"""Render a projected schedule using dateplan."""

import datetime

from dateplan import add_months


def next_billing_dates(start: datetime.date, count: int) -> list[datetime.date]:
    return [add_months(start, i) for i in range(1, count + 1)]

