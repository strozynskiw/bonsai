import unittest

from math_util import clamp


class ClampTest(unittest.TestCase):
    def test_value_within_range(self):
        self.assertEqual(clamp(5, 0, 10), 5)
        self.assertEqual(clamp(0, 0, 10), 0)
        self.assertEqual(clamp(10, 0, 10), 10)


if __name__ == "__main__":
    unittest.main()
