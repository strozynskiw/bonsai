import unittest

from billing.book import close


class TestBook(unittest.TestCase):
    def test_gross(self):
        event = {"id": "p1", "merchant": "hall", "kind": "sale", "cents": 1000}
        self.assertEqual(close([event]), [
            {"id": "p1", "merchant": "hall", "gross": 1000, "refunded": 0}
        ])

    def test_empty(self):
        self.assertEqual(close([]), [])
