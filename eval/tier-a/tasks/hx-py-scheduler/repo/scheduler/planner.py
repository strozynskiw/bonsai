"""Expand recurring jobs into concrete occurrences."""

from __future__ import annotations

from datetime import date, datetime, timedelta, timezone

from .calendar import clamp_day, localize, parse_zone
from .models import Daily, Job, Monthly, Occurrence, Weekly

UTC = timezone.utc
MAX_STEPS = 10000


def _as_utc(moment: datetime) -> datetime:
    if moment.tzinfo is None:
        raise ValueError("window bounds must be timezone-aware")
    return moment.astimezone(UTC)


def _next_start(current: datetime, job: Job, zone) -> datetime:
    """Return the local start of the occurrence that follows ``current``."""
    recurrence = job.recurrence
    if isinstance(recurrence, Daily):
        step = current.astimezone(UTC) + timedelta(days=recurrence.interval)
        return step.astimezone(zone)

    local = current.astimezone(zone)
    wall = local.timetz().replace(tzinfo=None)

    if isinstance(recurrence, Weekly):
        day = local.date()
        for _ in range(8):
            day += timedelta(days=1)
            if day.isoweekday() in recurrence.weekdays:
                break
        else:  # pragma: no cover - Weekly validates its weekdays
            raise RuntimeError("weekly recurrence has no weekday")
        step = (current.astimezone(UTC) + (day - local.date()) * 1).astimezone(zone)
        return step

    year, month = local.year, local.month
    month += 1
    if month > 12:
        year, month = year + 1, 1
    day_number = clamp_day(year, month, local.day)
    return localize(date(year, month, day_number), wall, zone)


def expand(job: Job, window_start: datetime, window_end: datetime) -> list[Occurrence]:
    """Return the job's occurrences inside ``[window_start, window_end)``."""
    zone = parse_zone(job.zone)
    lo = _as_utc(window_start)
    hi = _as_utc(window_end)
    if hi <= lo:
        return []

    cursor = localize(job.start, job.at, zone)
    found: list[Occurrence] = []
    for _ in range(MAX_STEPS):
        instant = cursor.astimezone(UTC)
        if instant >= hi:
            break
        if instant >= lo:
            found.append(Occurrence(job.id, cursor))
        cursor = _next_start(cursor, job, zone)
    else:  # pragma: no cover - defensive
        raise RuntimeError("expansion did not converge")

    found.sort(key=lambda occurrence: occurrence.start.astimezone(UTC))
    return found
