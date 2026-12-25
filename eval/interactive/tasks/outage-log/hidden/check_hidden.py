import unittest

from shop.checkout import Checkout
from shop.pool import Pool


class Gateway:
    error = None

    def charge(self, customer, amount):
        if self.error:
            raise self.error


class Hidden(unittest.TestCase):
    def test_nothing_leaks(self):
        pool, gateway = Pool(2), Gateway()
        checkout = Checkout(pool, gateway, lambda line: None)
        for _ in range(5):
            self.assertEqual(checkout.pay("r", "c", 10, "NOV15-2026-11-30", "2026-12-03"), 422)
        self.assertEqual(pool.in_use, 0)
        gateway.error = TimeoutError()
        self.assertEqual(checkout.pay("r", "c", 10, "", "2026-12-03"), 504)
        gateway.error = ValueError("boom")
        with self.assertRaises(ValueError):
            checkout.pay("r", "c", 10, "", "2026-12-03")
        self.assertEqual(pool.in_use, 0)


unittest.main()
