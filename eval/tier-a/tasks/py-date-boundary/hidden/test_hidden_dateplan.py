import datetime
import unittest

from dateplan import add_months, end_of_month, start_of_month
from schedule_report import next_billing_dates


class Hidden(unittest.TestCase):
    def test_jan31_leap_year_clamps_to_feb29(self):
        self.assertEqual(add_months(datetime.date(2024, 1, 31), 1), datetime.date(2024, 2, 29))

    def test_jan31_non_leap_clamps_to_feb28(self):
        self.assertEqual(add_months(datetime.date(2023, 1, 31), 1), datetime.date(2023, 2, 28))

    def test_day30_kept_when_target_month_has_30(self):
        self.assertEqual(add_months(datetime.date(2024, 6, 30), 1), datetime.date(2024, 7, 30))

    def test_31_to_30_clamp(self):
        self.assertEqual(add_months(datetime.date(2024, 5, 31), 1), datetime.date(2024, 6, 30))

    def test_negative_offset_clamps(self):
        self.assertEqual(add_months(datetime.date(2024, 3, 31), -1), datetime.date(2024, 2, 29))

    def test_year_rollover_with_clamp(self):
        self.assertEqual(add_months(datetime.date(2024, 10, 31), 4), datetime.date(2025, 2, 28))

    def test_month_end_functions_unchanged(self):
        self.assertEqual(start_of_month(datetime.date(2024, 7, 20)), datetime.date(2024, 7, 1))
        self.assertEqual(end_of_month(datetime.date(2024, 2, 1)), datetime.date(2024, 2, 29))

    def test_next_billing_dates_clamp(self):
        self.assertEqual(
            next_billing_dates(datetime.date(2024, 1, 31), 2),
            [datetime.date(2024, 2, 29), datetime.date(2024, 3, 31)],
        )


if __name__ == "__main__":
    unittest.main()

