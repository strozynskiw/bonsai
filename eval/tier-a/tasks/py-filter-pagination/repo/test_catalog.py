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


class CatalogTests(unittest.TestCase):
    def test_filter_category(self):
        self.assertEqual([p.id for p in filter_products(make(), category="media")], [1, 4])

    def test_filter_max_price(self):
        self.assertEqual([p.id for p in filter_products(make(), max_price=4.0)], [2, 3, 5])


if __name__ == "__main__":
    unittest.main()

