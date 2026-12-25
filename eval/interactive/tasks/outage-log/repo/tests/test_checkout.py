import unittest

from shop.checkout import Checkout
from shop.pool import Pool


class Gateway:
    def charge(self, customer, amount):
        self.last = (customer, amount)


class CheckoutTest(unittest.TestCase):
    def test_pay(self):
        pool, gateway = Pool(1), Gateway()
        checkout = Checkout(pool, gateway, print)
        self.assertEqual(checkout.pay("r-1", "c-1", 200, "XMAS10-2026-12-24", "2026-12-01"), 200)
        self.assertEqual(gateway.last, ("c-1", 180))
        self.assertEqual(pool.in_use, 0)
