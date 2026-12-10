import unittest

from exporter import export_csv


class ExporterTests(unittest.TestCase):
    def test_simple_export(self):
        self.assertEqual(export_csv([[1, 2], [3, 4]]), "1,2\n3,4")

    def test_headers(self):
        self.assertEqual(export_csv([[1, 2]], headers=["a", "b"]), "a,b\n1,2")


if __name__ == "__main__":
    unittest.main()

