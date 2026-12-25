import unittest

from billing.invoice import Invoice, Line


class InvoiceTest(unittest.TestCase):
    def test_total(self):
        invoice = Invoice("1", [Line("A", 2, 10.0), Line("B", 1, 5.5)])
        self.assertAlmostEqual(float(invoice.net), 25.5)
        self.assertAlmostEqual(float(invoice.tax), 5.87)
        self.assertAlmostEqual(float(invoice.total), 31.37)


if __name__ == "__main__":
    unittest.main()
