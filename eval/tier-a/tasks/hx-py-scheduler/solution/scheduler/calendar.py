"""Calendar helpers bridging local wall-clock times and instants."""

from __future__ import annotations

import calendar as _calendar
from datetime import date, datetime, time, timedelta, timezone
from zoneinfo import ZoneInfo

from .models import ScheduleError

UTC = timezone.utc
MINUTES_PER_DAY = 24 * 60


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


def _resolves_to(zone: ZoneInfo, naive: datetime) -> bool:
    """Whether ``naive`` exists as a wall-clock time in ``zone``."""
    candidate = naive.replace(tzinfo=zone)
    return candidate.astimezone(UTC).astimezone(zone).replace(tzinfo=None) == naive


def localize(day: date, at: time, zone: ZoneInfo) -> datetime:
    """Interpret ``day`` + ``at`` as a local wall clock in ``zone``.

    A wall time that does not exist (spring-forward gap) resolves to the first
    valid instant at or after it.  An ambiguous wall time (fall-back overlap)
    resolves to the earlier of the two instants.
    """
    naive = datetime.combine(day, at)
    if not _resolves_to(zone, naive):
        probe = naive
        for _ in range(MINUTES_PER_DAY):
            probe += timedelta(minutes=1)
            if _resolves_to(zone, probe):
                return probe.replace(tzinfo=zone)
        raise ScheduleError(f"cannot resolve local time {naive!r} in {zone.key}")

    candidate = naive.replace(tzinfo=zone)
    other = naive.replace(tzinfo=zone, fold=1)
    if other.utcoffset() != candidate.utcoffset() and other < candidate:
        return other
    return candidate
