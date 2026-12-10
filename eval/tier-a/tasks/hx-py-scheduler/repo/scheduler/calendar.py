"""Calendar helpers bridging local wall-clock times and instants."""

from __future__ import annotations

import calendar as _calendar
from datetime import date, datetime, time
from zoneinfo import ZoneInfo

from .models import ScheduleError


def parse_zone(name: str) -> ZoneInfo:
    """Load an IANA zone, raising :class:`ScheduleError` for unknown names."""
    try:
        return ZoneInfo(name)
    except Exception as exc:  # ZoneInfoNotFoundError, ValueError, OSError
        raise ScheduleError(f"unknown time zone: {name!r}") from exc


def days_in_month(year: int, month: int) -> int:
    """Number of days in ``month`` of ``year``."""
    return _calendar.monthrange(year, month)[1]


def clamp_day(year: int, month: int, day: int) -> int:
    """Clamp ``day`` to the real length of the month."""
    return min(day, days_in_month(year, month))


def shift_month(year: int, month: int, months: int) -> tuple[int, int]:
    """Return the ``(year, month)`` that is ``months`` away from ``year-month``."""
    index = year * 12 + (month - 1) + months
    new_year, new_month = divmod(index, 12)
    return new_year, new_month + 1


def localize(day: date, at: time, zone: ZoneInfo) -> datetime:
    """Interpret ``day`` + ``at`` as a local wall clock in ``zone``."""
    return datetime.combine(day, at, tzinfo=zone)
