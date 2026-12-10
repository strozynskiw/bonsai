"""Visible tests for occurrence expansion."""

import unittest
from datetime import date, datetime, time, timezone
from zoneinfo import ZoneInfo

from scheduler import Daily, Job, Monthly, Weekly, expand

WARSAW = ZoneInfo("Europe/Warsaw")


def utc(year, month, day, hour=0):
    return datetime(year, month, day, hour, tzinfo=timezone.utc)


def make_job(**overrides):
    values = {
        "id": "nightly",
        "title": "Nightly maintenance",
        "zone": "Europe/Warsaw",
        "at": time(9, 0),
        "start": date(2026, 2, 2),
        "recurrence": Daily(),
    }
    values.update(overrides)
    return Job(**values)


class PlannerTest(unittest.TestCase):
    def test_daily_expands_inside_window(self):
        job = make_job()
        starts = expand(job, utc(2026, 2, 2), utc(2026, 2, 5))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in starts],
            [date(2026, 2, 2), date(2026, 2, 3), date(2026, 2, 4)],
        )

    def test_weekly_expands_on_selected_weekdays(self):
        job = make_job(recurrence=Weekly((1, 3, 5)), start=date(2026, 2, 2))
        starts = expand(job, utc(2026, 2, 2), utc(2026, 2, 9))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in starts],
            [date(2026, 2, 2), date(2026, 2, 4), date(2026, 2, 6)],
        )

    def test_window_end_is_exclusive(self):
        job = make_job()
        starts = expand(job, utc(2026, 2, 3), utc(2026, 2, 5))
        self.assertEqual(len(starts), 2)
        self.assertEqual(starts[-1].start.astimezone(WARSAW).date(), date(2026, 2, 4))

    def test_monthly_mid_month(self):
        job = make_job(recurrence=Monthly(15), start=date(2026, 1, 15))
        starts = expand(job, utc(2026, 1, 1), utc(2026, 4, 1))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in starts],
            [date(2026, 1, 15), date(2026, 2, 15), date(2026, 3, 15)],
        )

    def test_empty_window(self):
        job = make_job()
        self.assertEqual(expand(job, utc(2026, 2, 5), utc(2026, 2, 5)), [])

    def test_wall_clock_is_preserved_inside_a_quiet_month(self):
        job = make_job()
        starts = expand(job, utc(2026, 2, 2), utc(2026, 2, 6))
        self.assertTrue(all(moment.hour == 9 for moment in (o.start for o in starts)))


if __name__ == "__main__":
    unittest.main()
