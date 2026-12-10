import unittest

from math_util import clamp


class HiddenClamp(unittest.TestCase):
    def test_above_upper_bound(self):
        self.assertEqual(clamp(20, 0, 10), 10)
        self.assertEqual(clamp(100, -5, 5), 5)

    def test_below_lower_bound(self):
        self.assertEqual(clamp(-20, 0, 10), 0)

    def test_within_range(self):
        self.assertEqual(clamp(7, 0, 10), 7)


if __name__ == "__main__":
    unittest.main()
