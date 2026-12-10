import unittest

from catalog import Product, filter_products


def make():
    return [
        Product(1, "Book", "media", 10.0),
        Product(2, "Pen", "stationery", 1.5),
        Product(3, "Notebook", "stationery", 4.0),
        Product(4, "Magazine", "media", 6.0),
        Product(5, "Eraser", "stationery", 0.75),
    ]


class Hidden(unittest.TestCase):
    def test_default_unchanged(self):
        self.assertEqual([p.id for p in filter_products(make(), category="stationery")], [2, 3, 5])

    def test_limit(self):
        self.assertEqual([p.id for p in filter_products(make(), limit=2)], [1, 2])

    def test_offset(self):
        self.assertEqual([p.id for p in filter_products(make(), offset=3)], [4, 5])

    def test_offset_and_limit(self):
        self.assertEqual([p.id for p in filter_products(make(), offset=1, limit=2)], [2, 3])

    def test_offset_past_end(self):
        self.assertEqual(filter_products(make(), offset=100), [])

    def test_limit_zero(self):
        self.assertEqual(filter_products(make(), limit=0), [])

    def test_limit_none_means_no_limit(self):
        self.assertEqual([p.id for p in filter_products(make(), limit=None)], [1, 2, 3, 4, 5])

    def test_compose_with_filters(self):
        got = filter_products(make(), category="stationery", max_price=2.0, offset=1, limit=10)
        self.assertEqual([p.id for p in got], [5])


if __name__ == "__main__":
    unittest.main()

