"""In-memory store for planned occurrences."""

from __future__ import annotations

from datetime import datetime, timezone
from typing import Iterable, Optional

from .models import Job, Occurrence, ScheduleError


class OccurrenceStore:
    """Keeps the planned occurrences, ignoring repeats of the same identity."""

    def __init__(self) -> None:
        self._items: list[Occurrence] = []
        self._seen: set[object] = set()
        self._jobs: dict[str, Job] = {}

    def register(self, job: Job) -> None:
        """Remember the job definition so reports can look it up by id."""
        if job.id in self._jobs:
            raise ScheduleError(f"job already registered: {job.id}")
        self._jobs[job.id] = job

    def job(self, job_id: str) -> Optional[Job]:
        return self._jobs.get(job_id)

    def add_occurrences(self, occurrences: Iterable[Occurrence]) -> int:
        """Store new occurrences and return how many were actually added."""
        added = 0
        for occurrence in occurrences:
            identity = occurrence.start.date()
            if identity in self._seen:
                continue
            self._seen.add(identity)
            self._items.append(occurrence)
            added += 1
        return added

    def occurrences(self, job_id: Optional[str] = None) -> list[Occurrence]:
        """Stored occurrences in insertion order, optionally for one job."""
        if job_id is None:
            return list(self._items)
        return [item for item in self._items if item.job_id == job_id]

    def due(self, window_start: datetime, window_end: datetime) -> list[Occurrence]:
        """Occurrences whose instant falls in ``[window_start, window_end)``."""
        lo = window_start.astimezone(timezone.utc)
        hi = window_end.astimezone(timezone.utc)
        return [item for item in self._items if lo <= item.start.astimezone(timezone.utc) < hi]

    def count(self) -> int:
        return len(self._items)
