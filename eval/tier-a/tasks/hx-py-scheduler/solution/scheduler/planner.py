"""Expand recurring jobs into concrete occurrences."""

from __future__ import annotations

from datetime import date, datetime, timedelta, timezone
from typing import Iterator

from .calendar import clamp_day, localize, parse_zone
from .models import Daily, Job, Monthly, Occurrence, Weekly

UTC = timezone.utc


def _as_utc(moment: datetime) -> datetime:
    if moment.tzinfo is None:
        raise ValueError("window bounds must be timezone-aware")
    return moment.astimezone(UTC)


def _candidate_days(job: Job, zone, first_day: date, last_day: date) -> Iterator[date]:
    """Yield the local dates that could carry an occurrence in the window."""
    recurrence = job.recurrence
    anchor = job.start

    if isinstance(recurrence, Daily):
        day = anchor
        if first_day > day:
            elapsed = (first_day - day).days
            day += timedelta(days=(elapsed // recurrence.interval) * recurrence.interval)
        while day <= last_day:
            yield day
            day += timedelta(days=recurrence.interval)
        return

    if isinstance(recurrence, Weekly):
        day = max(anchor, first_day)
        while day <= last_day:
            if day.isoweekday() in recurrence.weekdays:
                yield day
            day += timedelta(days=1)
        return

    index = anchor.year * 12 + (anchor.month - 1)
    last_index = last_day.year * 12 + (last_day.month - 1)
    while index <= last_index:
        year, month_index = divmod(index, 12)
        month = month_index + 1
        day = date(year, month, clamp_day(year, month, recurrence.day))
        if day >= anchor:
            yield day
        index += 1


def expand(job: Job, window_start: datetime, window_end: datetime) -> list[Occurrence]:
    """Return the job's occurrences inside ``[window_start, window_end)``."""
    zone = parse_zone(job.zone)
    lo = _as_utc(window_start)
    hi = _as_utc(window_end)
    if hi <= lo:
        return []

    first_day = lo.astimezone(zone).date() - timedelta(days=1)
    last_day = hi.astimezone(zone).date() + timedelta(days=1)
    found: list[Occurrence] = []
    for day in _candidate_days(job, zone, first_day, last_day):
        moment = localize(day, job.at, zone)
        instant = moment.astimezone(UTC)
        if lo <= instant < hi:
            found.append(Occurrence(job.id, moment))

    found.sort(key=lambda occurrence: occurrence.start.astimezone(UTC))
    return found
