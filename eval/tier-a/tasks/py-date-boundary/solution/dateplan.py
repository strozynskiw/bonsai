"""Date arithmetic helpers for the scheduling tool."""

import calendar
import datetime


def start_of_month(d: datetime.date) -> datetime.date:
    return datetime.date(d.year, d.month, 1)


def end_of_month(d: datetime.date) -> datetime.date:
    return datetime.date(d.year, d.month, calendar.monthrange(d.year, d.month)[1])


def add_months(d: datetime.date, n: int) -> datetime.date:
    """Return the date `n` months from `d`, keeping the day-of-month."""
    total = d.year * 12 + (d.month - 1) + n
    year, month = divmod(total, 12)
    month += 1
    last = calendar.monthrange(year, month)[1]
    return datetime.date(year, month, min(d.day, last))
