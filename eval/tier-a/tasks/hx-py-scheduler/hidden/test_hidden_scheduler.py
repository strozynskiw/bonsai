"""Hidden checks for occurrence planning across DST, month ends and storage."""

import unittest
from datetime import date, datetime, time, timezone
from zoneinfo import ZoneInfo

from scheduler import (
    Daily,
    Job,
    Monthly,
    Occurrence,
    OccurrenceStore,
    Weekly,
    expand,
)

WARSAW = ZoneInfo("Europe/Warsaw")


def utc(year, month, day, hour=0, minute=0):
    return datetime(year, month, day, hour, minute, tzinfo=timezone.utc)


def job(**overrides):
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


def instants(occurrences):
    return [occurrence.start.astimezone(timezone.utc) for occurrence in occurrences]


class HiddenPlanner(unittest.TestCase):
    def test_daily_keeps_wall_clock_across_fall_back(self):
        occurrence_job = job(start=date(2026, 10, 23))
        got = expand(occurrence_job, utc(2026, 10, 24), utc(2026, 10, 27))
        self.assertEqual(
            instants(got),
            [utc(2026, 10, 24, 7), utc(2026, 10, 25, 8), utc(2026, 10, 26, 8)],
        )
        self.assertEqual(
            [(moment.hour, moment.utcoffset().total_seconds() / 3600) for moment in (o.start for o in got)],
            [(9, 2), (9, 1), (9, 1)],
        )

    def test_daily_wall_clock_in_spring_forward_gap(self):
        occurrence_job = job(at=time(2, 30), start=date(2026, 3, 27))
        got = expand(occurrence_job, utc(2026, 3, 27), utc(2026, 3, 31))
        self.assertEqual(
            instants(got),
            [
                utc(2026, 3, 27, 1, 30),
                utc(2026, 3, 28, 1, 30),
                utc(2026, 3, 29, 1, 0),
                utc(2026, 3, 30, 0, 30),
            ],
        )
        shifted = got[2].start.astimezone(WARSAW)
        self.assertEqual((shifted.hour, shifted.minute), (3, 0))
        self.assertEqual(got[3].start.astimezone(WARSAW).hour, 2)

    def test_ambiguous_wall_clock_uses_earlier_instant(self):
        occurrence_job = job(at=time(2, 30), start=date(2026, 10, 24))
        got = expand(occurrence_job, utc(2026, 10, 24), utc(2026, 10, 27))
        self.assertEqual(
            instants(got),
            [utc(2026, 10, 24, 0, 30), utc(2026, 10, 25, 0, 30), utc(2026, 10, 26, 1, 30)],
        )

    def test_monthly_keeps_anchor_after_short_month(self):
        occurrence_job = job(recurrence=Monthly(31), start=date(2026, 1, 31))
        got = expand(occurrence_job, utc(2026, 1, 1), utc(2026, 5, 1))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in got],
            [date(2026, 1, 31), date(2026, 2, 28), date(2026, 3, 31), date(2026, 4, 30)],
        )

    def test_monthly_in_a_leap_year_clamps_to_29(self):
        occurrence_job = job(
            recurrence=Monthly(31), start=date(2024, 1, 31), at=time(9, 0)
        )
        got = expand(occurrence_job, utc(2024, 1, 1), utc(2024, 3, 31))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in got],
            [date(2024, 1, 31), date(2024, 2, 29)],
        )

    def test_window_is_half_open_on_instants(self):
        occurrence_job = job(start=date(2026, 2, 25))
        got = expand(occurrence_job, utc(2026, 3, 1, 8), utc(2026, 3, 2, 8))
        self.assertEqual(instants(got), [utc(2026, 3, 1, 8)])
        self.assertEqual(expand(occurrence_job, utc(2026, 3, 1, 7), utc(2026, 3, 1, 8)), [])

    def test_window_before_the_first_run_is_empty(self):
        occurrence_job = job(start=date(2026, 3, 1))
        self.assertEqual(expand(occurrence_job, utc(2026, 2, 1), utc(2026, 3, 1)), [])

    def test_daily_interval_counts_from_the_start_date(self):
        occurrence_job = job(recurrence=Daily(3), start=date(2026, 2, 2))
        got = expand(occurrence_job, utc(2026, 2, 5), utc(2026, 2, 14))
        self.assertEqual(
            [occurrence.start.astimezone(WARSAW).date() for occurrence in got],
            [date(2026, 2, 5), date(2026, 2, 8), date(2026, 2, 11)],
        )

    def test_weekly_keeps_wall_clock_across_fall_back(self):
        occurrence_job = job(
            recurrence=Weekly((6, 7)), start=date(2026, 10, 3), at=time(2, 30)
        )
        got = expand(occurrence_job, utc(2026, 10, 3), utc(2026, 10, 26))
        self.assertEqual(
            instants(got),
            [
                utc(2026, 10, 3, 0, 30),
                utc(2026, 10, 4, 0, 30),
                utc(2026, 10, 10, 0, 30),
                utc(2026, 10, 11, 0, 30),
                utc(2026, 10, 17, 0, 30),
                utc(2026, 10, 18, 0, 30),
                utc(2026, 10, 24, 0, 30),
                utc(2026, 10, 25, 0, 30),
            ],
        )

    def test_expansion_is_sorted_and_free_of_duplicates(self):
        occurrence_job = job(start=date(2026, 3, 20), at=time(2, 30))
        got = expand(occurrence_job, utc(2026, 3, 20), utc(2026, 4, 10))
        keys = [occurrence.key for occurrence in got]
        self.assertEqual(len(keys), len(set(keys)))
        self.assertEqual(keys, sorted(keys))


class HiddenStore(unittest.TestCase):
    def test_two_jobs_at_the_same_instant_are_both_stored(self):
        store = OccurrenceStore()
        first = expand(job(id="alpha"), utc(2026, 2, 2), utc(2026, 2, 4))
        second = expand(job(id="beta"), utc(2026, 2, 2), utc(2026, 2, 4))
        self.assertEqual(store.add_occurrences(first + second), 4)
        self.assertEqual(store.count(), 4)
        self.assertEqual(store.add_occurrences(first + second), 0)

    def test_same_job_and_instant_is_stored_once(self):
        store = OccurrenceStore()
        moment = datetime(2026, 2, 2, 9, 0, tzinfo=WARSAW)
        self.assertEqual(
            store.add_occurrences(
                [
                    Occurrence("alpha", moment),
                    Occurrence("alpha", moment.astimezone(timezone.utc)),
                ]
            ),
            1,
        )

    def test_different_instants_on_the_same_day_both_fit(self):
        store = OccurrenceStore()
        first = Occurrence("alpha", datetime(2026, 2, 2, 9, 0, tzinfo=WARSAW))
        second = Occurrence("alpha", datetime(2026, 2, 2, 17, 0, tzinfo=WARSAW))
        self.assertEqual(store.add_occurrences([first, second]), 2)


if __name__ == "__main__":
    unittest.main()
