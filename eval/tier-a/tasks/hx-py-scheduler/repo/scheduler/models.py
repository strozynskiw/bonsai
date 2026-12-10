"""Domain types for the maintenance scheduler."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, time, timezone
from typing import Union


class ScheduleError(ValueError):
    """Raised when a job or recurrence specification is invalid."""


@dataclass(frozen=True)
class Daily:
    """Every ``interval`` days, counted from the job start date."""

    interval: int = 1

    def __post_init__(self) -> None:
        if isinstance(self.interval, bool) or not isinstance(self.interval, int):
            raise ScheduleError("daily interval must be an int")
        if self.interval < 1:
            raise ScheduleError("daily interval must be >= 1")


@dataclass(frozen=True)
class Weekly:
    """Every listed weekday (ISO numbering: 1 = Monday ... 7 = Sunday)."""

    weekdays: tuple[int, ...]

    def __post_init__(self) -> None:
        if not self.weekdays:
            raise ScheduleError("weekly recurrence needs at least one weekday")
        seen: set[int] = set()
        for day in self.weekdays:
            if isinstance(day, bool) or not isinstance(day, int) or not 1 <= day <= 7:
                raise ScheduleError(f"weekday out of range: {day!r}")
            if day in seen:
                raise ScheduleError(f"duplicate weekday: {day}")
            seen.add(day)


@dataclass(frozen=True)
class Monthly:
    """A day of the month, clamped to the real length of each month."""

    day: int = 1

    def __post_init__(self) -> None:
        if isinstance(self.day, bool) or not isinstance(self.day, int) or not 1 <= self.day <= 31:
            raise ScheduleError(f"monthly day out of range: {self.day!r}")


Recurrence = Union[Daily, Weekly, Monthly]


@dataclass(frozen=True)
class Job:
    """A recurring maintenance job defined in local wall-clock time."""

    id: str
    title: str
    zone: str
    at: time
    start: date
    recurrence: Recurrence = Daily()

    def __post_init__(self) -> None:
        if not self.id:
            raise ScheduleError("job id must not be empty")
        if self.at.tzinfo is not None:
            raise ScheduleError("job time must be a naive wall clock")
        if not isinstance(self.recurrence, (Daily, Weekly, Monthly)):
            raise ScheduleError(f"unsupported recurrence: {self.recurrence!r}")


@dataclass(frozen=True)
class Occurrence:
    """One concrete run of a job: the job id plus the instant it starts."""

    job_id: str
    start: datetime

    def __post_init__(self) -> None:
        if self.start.tzinfo is None:
            raise ScheduleError("occurrence start must be timezone-aware")

    @property
    def key(self) -> tuple[str, datetime]:
        """Identity of this occurrence, independent of the display zone."""
        return (self.job_id, self.start.astimezone(timezone.utc))
