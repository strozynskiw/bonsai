import datetime
import unittest

from dateplan import add_months, end_of_month, start_of_month


class DateplanTests(unittest.TestCase):
    def test_add_months_keeps_day_when_month_long_enough(self):
        self.assertEqual(add_months(datetime.date(2024, 1, 15), 1), datetime.date(2024, 2, 15))
        self.assertEqual(add_months(datetime.date(2024, 3, 10), -1), datetime.date(2024, 2, 10))

    def test_add_months_year_rollover(self):
        self.assertEqual(add_months(datetime.date(2024, 12, 1), 1), datetime.date(2025, 1, 1))

    def test_month_end_helpers(self):
        self.assertEqual(start_of_month(datetime.date(2024, 3, 15)), datetime.date(2024, 3, 1))
        self.assertEqual(end_of_month(datetime.date(2024, 2, 15)), datetime.date(2024, 2, 29))


if __name__ == "__main__":
    unittest.main()

