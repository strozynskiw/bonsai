import unittest

from exporter import export_csv


class Hidden(unittest.TestCase):
    def test_simple_rows_unchanged(self):
        self.assertEqual(export_csv([[1, 2], [3, 4]], headers=["a", "b"]), "a,b\n1,2\n3,4")

    def test_comma_quoted(self):
        self.assertEqual(export_csv([["hello, world", "x"]]), '"hello, world",x')

    def test_double_quote_escaped(self):
        self.assertEqual(export_csv([['say "hi"']]), '"say ""hi"""')

    def test_newline_quoted(self):
        self.assertEqual(export_csv([["line1\nline2", "y"]]), '"line1\nline2",y')

    def test_cr_quoted(self):
        self.assertEqual(export_csv([["a\rb"]]), '"a\rb"')

    def test_none_becomes_empty(self):
        self.assertEqual(export_csv([[None, "x"]]), ",x")

    def test_headers_quoted_too(self):
        self.assertEqual(export_csv([[1]], headers=["has,comma"]), '"has,comma"\n1')

    def test_mixed_types(self):
        self.assertEqual(export_csv([["a", 3.5, True]]), "a,3.5,True")


if __name__ == "__main__":
    unittest.main()

