import unittest

from billing import compute_total


class HiddenBilling(unittest.TestCase):
    def test_new_york(self):
        self.assertEqual(compute_total(20000, "NY"), 21775)

    def test_california_control(self):
        self.assertEqual(compute_total(20000, "CA"), 21450)

    def test_unknown_state(self):
        self.assertEqual(compute_total(20000, "ZZ"), 20000)


if __name__ == "__main__":
    unittest.main()
