"""Visible tests for the scheduler models."""

import unittest
from datetime import date, datetime, time, timezone
from zoneinfo import ZoneInfo

from scheduler import Daily, Job, Monthly, Occurrence, ScheduleError, Weekly


class ModelsTest(unittest.TestCase):
    def test_daily_defaults_to_one(self):
        self.assertEqual(Daily().interval, 1)

    def test_daily_rejects_non_positive_interval(self):
        with self.assertRaises(ScheduleError):
            Daily(0)

    def test_weekly_rejects_duplicate_weekdays(self):
        with self.assertRaises(ScheduleError):
            Weekly((1, 1))

    def test_weekly_rejects_out_of_range_weekday(self):
        with self.assertRaises(ScheduleError):
            Weekly((0, 3))

    def test_monthly_rejects_out_of_range_day(self):
        with self.assertRaises(ScheduleError):
            Monthly(0)
        with self.assertRaises(ScheduleError):
            Monthly(32)

    def test_job_requires_naive_wall_clock(self):
        with self.assertRaises(ScheduleError):
            Job(
                id="nightly",
                title="Nightly",
                zone="Europe/Warsaw",
                at=time(9, 0, tzinfo=timezone.utc),
                start=date(2026, 2, 1),
            )

    def test_occurrence_key_is_utc(self):
        occurrence = Occurrence(
            "nightly", datetime(2026, 2, 1, 9, 0, tzinfo=ZoneInfo("Europe/Warsaw"))
        )
        self.assertEqual(occurrence.key[0], "nightly")
        self.assertEqual(occurrence.key[1].tzinfo, timezone.utc)
        self.assertEqual(occurrence.key[1].hour, 8)


if __name__ == "__main__":
    unittest.main()
