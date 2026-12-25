import argparse
import csv
import json
import sys

from .invoice import Invoice, Line
from .money import show


def load(path):
    with open(path, encoding="utf-8") as handle:
        data = json.load(handle)
    invoice = Invoice(data["number"], vat=data.get("vat", 23))
    for item in data["lines"]:
        invoice.add(
            Line(item["sku"], item["quantity"], item["unit_price"], item.get("discount", 0))
        )
    return invoice


def render(invoice):
    rows = [f"Invoice {invoice.number}"]
    for line in invoice.lines:
        rows.append(f"{line.sku}  {line.quantity} x {show(line.unit_price)}  {show(line.total)}")
    rows.append(f"Net {show(invoice.net)}")
    rows.append(f"VAT {show(invoice.tax)}")
    rows.append(f"Total {show(invoice.total)}")
    return "\n".join(rows)


def write_csv(invoice, out):
    def number(value):
        return show(value).replace(".", ",")

    writer = csv.writer(out, delimiter=";", lineterminator="\n")
    writer.writerow(["sku", "quantity", "unit_price", "line_total"])
    for line in invoice.lines:
        writer.writerow([line.sku, line.quantity, number(line.unit_price), number(line.total)])
    writer.writerow(["TOTAL", "", "", number(invoice.total)])


def main(argv=None):
    parser = argparse.ArgumentParser(prog="billing")
    parser.add_argument("order")
    parser.add_argument("--csv", action="store_true")
    args = parser.parse_args(argv)
    invoice = load(args.order)
    if args.csv:
        write_csv(invoice, sys.stdout)
    else:
        print(render(invoice))
    return 0


if __name__ == "__main__":
    sys.exit(main())
