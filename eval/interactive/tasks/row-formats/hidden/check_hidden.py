import unittest

import assignments
import ndrows
import queryrows
import semicolon


class Rows(unittest.TestCase):
    def test_empty(self):
        for module in (assignments, ndrows, queryrows, semicolon):
            with self.subTest(module=module):
                self.assertEqual(module.decode(""), [])

    def test_scalars(self):
        self.assertEqual(ndrows.decode('null\n"hello"\nfalse'), [None, "hello", False])

    def test_nested(self):
        self.assertEqual(ndrows.decode('{"k":[2]}\n[1]'), [{"k": [2]}, [1]])

    def test_blank_lines(self):
        self.assertEqual(ndrows.decode("  \n2\r\n\t\n1"), [2, 1])

    def test_bad_json(self):
        with self.assertRaises(ValueError):
            ndrows.decode("1\ninvalid")

    def test_quoted(self):
        self.assertEqual(semicolon.decode('"a;b";"c""d"'), [["a;b", 'c"d']])

    def test_multiline(self):
        self.assertEqual(semicolon.decode('1;"a\nb"\n2;c'), [["1", "a\nb"], ["2", "c"]])

    def test_empty_fields(self):
        self.assertEqual(semicolon.decode('\n;\n""\n'), [["", ""], [""]])

    def test_spaces(self):
        self.assertEqual(semicolon.decode(' x ;y \r\n'), [[" x ", "y "]])

    def test_repeated_key(self):
        self.assertEqual(assignments.decode(" a = 1=2 \na="), [("a", "1=2"), ("a", "")])

    def test_comments(self):
        self.assertEqual(assignments.decode("  # x=1\n \nb=#2"), [("b", "#2")])

    def test_missing_equals(self):
        with self.assertRaises(ValueError):
            assignments.decode("a=1\nb")

    def test_empty_key(self):
        with self.assertRaises(ValueError):
            assignments.decode("   = 1")

    def test_plus(self):
        self.assertEqual(queryrows.decode("first+name=a%2Bb+c"), [("first name", "a+b c")])

    def test_utf8(self):
        self.assertEqual(queryrows.decode("?a=%C5%82"), [("a", "ł")])

    def test_query_order(self):
        self.assertEqual(queryrows.decode("x=1&y=&x=3"), [("x", "1"), ("y", ""), ("x", "3")])

    def test_escaped_separators(self):
        self.assertEqual(queryrows.decode("?a=%26%3D%3F"), [("a", "&=?")])


unittest.main()
