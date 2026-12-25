# billing

`python3 -m billing.cli order.json` prints an invoice.

Rules agreed with finance:

- Prices are net, in PLN, with two decimals.
- A line total is quantity x unit price, less the line's discount percentage,
  rounded half up to a cent.
- VAT is charged on the sum of the line totals and rounded half up to a cent.
