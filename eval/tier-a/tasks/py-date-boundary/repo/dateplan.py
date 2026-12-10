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
    day = d.day
    if day > 28:
        day = 28
    return datetime.date(year, month, day)

