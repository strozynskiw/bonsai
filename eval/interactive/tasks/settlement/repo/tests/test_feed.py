import unittest

from billing.feed import normalize


class TestFeed(unittest.TestCase):
    def test_integer_sale(self):
        events = [{"id": "p1", "merchant": "hall", "kind": "sale", "cents": 1000}]
        self.assertEqual(normalize(events), events)

    def test_unknown_kind(self):
        with self.assertRaises(ValueError):
            normalize([{"id": "p", "merchant": "hall", "kind": "fee", "cents": 10}])
