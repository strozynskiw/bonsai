import unittest

from metrics import SampleStore


class MetricsTests(unittest.TestCase):
    def test_basic_stats(self):
        s = SampleStore()
        s.add(1)
        s.add(2)
        s.add(3)
        self.assertEqual(s.stats(), {"count": 3, "mean": 2.0, "min": 1, "max": 3})

    def test_empty(self):
        self.assertEqual(SampleStore().stats(), {"count": 0, "mean": 0.0, "min": None, "max": None})


if __name__ == "__main__":
    unittest.main()

