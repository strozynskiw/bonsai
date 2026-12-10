"""Visible tests for the occurrence store."""

import unittest
from datetime import datetime, timezone
from zoneinfo import ZoneInfo

from scheduler import Job, Occurrence, OccurrenceStore, ScheduleError

WARSAW = ZoneInfo("Europe/Warsaw")


def occurrence(job_id, year, month, day, hour=9):
    return Occurrence(job_id, datetime(year, month, day, hour, tzinfo=WARSAW))


class StoreTest(unittest.TestCase):
    def test_adding_the_same_batch_twice_is_idempotent(self):
        store = OccurrenceStore()
        batch = [occurrence("nightly", 2026, 2, 2), occurrence("nightly", 2026, 2, 3)]
        self.assertEqual(store.add_occurrences(batch), 2)
        self.assertEqual(store.add_occurrences(batch), 0)
        self.assertEqual(store.count(), 2)

    def test_occurrences_keeps_insertion_order(self):
        store = OccurrenceStore()
        store.add_occurrences(
            [occurrence("b", 2026, 2, 3), occurrence("a", 2026, 2, 2)]
        )
        self.assertEqual([item.job_id for item in store.occurrences()], ["b", "a"])

    def test_occurrences_can_be_filtered_by_job(self):
        store = OccurrenceStore()
        store.add_occurrences(
            [occurrence("a", 2026, 2, 2), occurrence("b", 2026, 2, 3)]
        )
        self.assertEqual([item.job_id for item in store.occurrences("b")], ["b"])

    def test_due_uses_a_half_open_window(self):
        store = OccurrenceStore()
        store.add_occurrences([occurrence("a", 2026, 2, 2), occurrence("a", 2026, 2, 3)])
        window_start = datetime(2026, 2, 2, 12, tzinfo=timezone.utc)
        window_end = datetime(2026, 2, 4, tzinfo=timezone.utc)
        self.assertEqual(
            [item.start.astimezone(WARSAW).day for item in store.due(window_start, window_end)],
            [3],
        )

    def test_register_rejects_duplicate_job_ids(self):
        store = OccurrenceStore()
        job = Job(
            id="nightly",
            title="Nightly",
            zone="Europe/Warsaw",
            at=datetime(2026, 2, 2, 9, 0).time(),
            start=datetime(2026, 2, 2).date(),
        )
        store.register(job)
        self.assertIs(store.job("nightly"), job)
        with self.assertRaises(ScheduleError):
            store.register(job)


if __name__ == "__main__":
    unittest.main()
