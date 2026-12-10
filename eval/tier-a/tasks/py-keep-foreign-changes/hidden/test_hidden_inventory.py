import unittest

from inventory import Item, low_stock, total_value


class Hidden(unittest.TestCase):
    def test_total_uses_quantity(self):
        items = [Item("a", 250, 4), Item("b", 1000, 1), Item("c", 99, 0)]
        self.assertEqual(total_value(items), 2000)

    def test_empty(self):
        self.assertEqual(total_value([]), 0)

    def test_low_stock_unchanged(self):
        self.assertEqual(low_stock([Item("z", 1, 1), Item("a", 1, 9), Item("m", 1, 0)]), ["m", "z"])


if __name__ == "__main__":
    unittest.main()
