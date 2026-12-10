import unittest

from schedule import utc_hour


class ScheduleTest(unittest.TestCase):
    def test_local_to_utc(self):
        self.assertEqual(utc_hour(10), 8)


if __name__ == "__main__":
    unittest.main()
