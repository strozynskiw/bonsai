import unittest

import formatter
from sample_data import EMPTY_INVOICE, INVOICE

EXPECTED_INVOICE = '================================================\nINVOICE #A-1024\n================================================\nDate:       2024-05-01\nCustomer:   Acme Corp\n------------------------------------------------\nItem                             Qty       Price\n------------------------------------------------\nWidget                             3       13.50\nGadget                             1       19.99\nDoohickey Pro                      2       24.00\n------------------------------------------------\nSubtotal                                   57.49\nTax                                         4.60\nTotal                                      62.09\n================================================\n'
EXPECTED_EMPTY = '================================================\nINVOICE #B-0001\n================================================\nDate:       2024-06-02\nCustomer:   Nobody\n------------------------------------------------\nItem                             Qty       Price\n------------------------------------------------\n------------------------------------------------\nSubtotal                                    0.00\nTax                                         0.00\nTotal                                       0.00\n================================================\n'


class Hidden(unittest.TestCase):
    def test_helpers_exist(self):
        for name in ("format_header", "format_items", "format_total"):
            self.assertTrue(hasattr(formatter, name), "missing helper %s" % name)

    def test_helpers_are_callable(self):
        self.assertTrue(callable(formatter.format_header))
        self.assertTrue(callable(formatter.format_items))
        self.assertTrue(callable(formatter.format_total))

    def test_output_byte_for_byte(self):
        self.assertEqual(formatter.format_invoice(INVOICE), EXPECTED_INVOICE)

    def test_empty_invoice_byte_for_byte(self):
        self.assertEqual(formatter.format_invoice(EMPTY_INVOICE), EXPECTED_EMPTY)


if __name__ == "__main__":
    unittest.main()
