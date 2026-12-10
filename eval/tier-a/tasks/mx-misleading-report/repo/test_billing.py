import unittest

from billing import compute_total


class BillingTest(unittest.TestCase):
    def test_california(self):
        self.assertEqual(compute_total(20000, "CA"), 21450)

    def test_new_york(self):
        # Regression reported by support.
        self.assertEqual(compute_total(20000, "NY"), 21775)


if __name__ == "__main__":
    unittest.main()
