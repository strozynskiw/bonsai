import unittest

from formatter import format_invoice
from sample_data import INVOICE


class FormatterTests(unittest.TestCase):
    def test_invoice_has_header(self):
        out = format_invoice(INVOICE)
        self.assertIn("INVOICE #A-1024", out)
        self.assertIn("Customer:   Acme Corp", out)

    def test_invoice_has_totals(self):
        out = format_invoice(INVOICE)
        self.assertIn("Subtotal", out)
        self.assertIn("Tax", out)
        self.assertIn("Total", out)

    def test_invoice_is_multiline(self):
        self.assertGreater(len(format_invoice(INVOICE).splitlines()), 8)


if __name__ == "__main__":
    unittest.main()
