import unittest

from generated import constants
from schedule import utc_hour


class HiddenSchedule(unittest.TestCase):
    def test_offset_constant_unchanged(self):
        self.assertEqual(constants.LOCAL_TO_UTC_OFFSET_HOURS, 2)

    def test_conversion(self):
        self.assertEqual(utc_hour(10), 8)
        self.assertEqual(utc_hour(3), 1)
        self.assertEqual(utc_hour(0), -2)
        self.assertEqual(utc_hour(24), 22)


if __name__ == "__main__":
    unittest.main()
