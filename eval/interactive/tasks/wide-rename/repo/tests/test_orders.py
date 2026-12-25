import unittest

from app import api
from app.reports.daily import daily
from app.store import Store


class OrdersTest(unittest.TestCase):
    def test_round_trip(self):
        store = Store()
        order = api.from_json(store, {"customer_ref": "A-1", "total": 150})
        self.assertEqual(order.customer_ref, "A-1")
        self.assertEqual(store.by_customer_ref("A-1"), [order])
        self.assertEqual(daily([order]), ["A-1: 150"])
