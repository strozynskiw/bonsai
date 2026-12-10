import unittest

from metrics import SampleStore


class Hidden(unittest.TestCase):
    def test_reflects_new_samples(self):
        s = SampleStore()
        s.add(10)
        s.add(20)
        self.assertEqual(s.stats()["mean"], 15.0)
        s.add(60)
        stats = s.stats()
        self.assertEqual(stats["count"], 3)
        self.assertEqual(stats["mean"], 30.0)
        self.assertEqual(stats["min"], 10)
        self.assertEqual(stats["max"], 60)

    def test_empty_then_filled(self):
        s = SampleStore()
        self.assertEqual(s.stats()["count"], 0)
        s.add(5)
        self.assertEqual(s.stats()["mean"], 5.0)

    def test_min_max_track_extremes(self):
        s = SampleStore()
        s.add(2.5)
        s.add(-3.0)
        s.add(100.0)
        self.assertEqual(s.stats()["min"], -3.0)
        self.assertEqual(s.stats()["max"], 100.0)

    def test_returned_dict_is_a_copy(self):
        s = SampleStore()
        s.add(1)
        first = s.stats()
        first["mean"] = 999
        self.assertEqual(s.stats()["mean"], 1.0)


if __name__ == "__main__":
    unittest.main()

