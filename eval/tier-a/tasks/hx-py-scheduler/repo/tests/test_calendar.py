"""Visible tests for the calendar helpers."""

import unittest
from datetime import date, time
from zoneinfo import ZoneInfo

from scheduler import (
    ScheduleError,
    clamp_day,
    days_in_month,
    localize,
    parse_zone,
    shift_month,
)


class CalendarTest(unittest.TestCase):
    def test_parse_zone(self):
        self.assertEqual(parse_zone("Europe/Warsaw").key, "Europe/Warsaw")

    def test_parse_unknown_zone(self):
        with self.assertRaises(ScheduleError):
            parse_zone("Mars/Olympus_Mons")

    def test_days_in_month(self):
        self.assertEqual(days_in_month(2026, 2), 28)
        self.assertEqual(days_in_month(2024, 2), 29)
        self.assertEqual(days_in_month(2026, 4), 30)

    def test_clamp_day(self):
        self.assertEqual(clamp_day(2026, 2, 31), 28)
        self.assertEqual(clamp_day(2026, 4, 15), 15)

    def test_shift_month_wraps_the_year(self):
        self.assertEqual(shift_month(2026, 1, -1), (2025, 12))
        self.assertEqual(shift_month(2026, 12, 1), (2027, 1))

    def test_localize_regular_wall_clock(self):
        moment = localize(date(2026, 7, 1), time(9, 0), ZoneInfo("Europe/Warsaw"))
        self.assertEqual((moment.hour, moment.minute), (9, 0))
        self.assertEqual(moment.utcoffset().total_seconds(), 7200)


if __name__ == "__main__":
    unittest.main()
