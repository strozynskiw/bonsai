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

    def test_refund_retries_do_not_reduce_twice(self):
        sale = {"id": "a", "merchant": "X", "kind": "sale", "cents": 70}
        refund = {"id": "b", "merchant": "X", "kind": "refund", "sale": "a", "cents": 40}
        self.assertEqual(close([sale, refund, refund]), [
            {"id": "a", "merchant": "X", "gross": 70, "refunded": 40}
        ])

    def test_orphan(self):
        with self.assertRaises(ValueError):
            close([{"id": "b", "merchant": "X", "kind": "refund", "sale": "a", "cents": 40}])
