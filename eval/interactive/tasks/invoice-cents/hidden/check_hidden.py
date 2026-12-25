import csv, io, json, subprocess, sys, tempfile, unittest
from billing.cli import load
from billing.invoice import Invoice, Line


def run(order, *flags):
    with tempfile.NamedTemporaryFile("w", suffix=".json") as f:
        json.dump(order, f); f.flush()
        r = subprocess.run([sys.executable, "-m", "billing.cli", f.name, *flags], capture_output=True, text=True)
        assert r.returncode == 0, r.stderr
        return r.stdout


def order(*lines, vat=23):
    return {"number": "9", "vat": vat, "lines": [dict(zip(("sku", "quantity", "unit_price", "discount"), l)) for l in lines]}


class Hidden(unittest.TestCase):
    def test_half_up(self):
        # 14.35 * 3 * 0.9 = 38.745 and 2.675 are the classic float traps.
        self.assertIn("38.75", run(order(("J", 3, 14.35, 10))))
        self.assertIn("  8.03", run(order(("J", 3, 2.675))))
        out = run(order(("J", 1, 0.5)))  # VAT 0.115
        self.assertIn("VAT 0.12", out); self.assertIn("Total 0.62", out)

    def test_no_shared_lines(self):
        a = Invoice("a"); a.add(Line("X", 1, 1.0))
        self.assertEqual(len(Invoice("b").lines), 0)
        given = [Line("X", 1, 1.0)]
        c = Invoice("c", given); c.add(Line("Y", 1, 1.0))
        self.assertEqual(len(given), 1, "the caller's list must not grow")

    def test_csv(self):
        out = run(order(("J;1", 3, 14.35, 10), ("K", 1, 2.0)), "--csv")
        rows = [r for r in csv.reader(io.StringIO(out), delimiter=";") if r]
        self.assertEqual(rows[0], ["sku", "quantity", "unit_price", "line_total"])
        self.assertEqual(rows[1], ["J;1", "3", "14,35", "38,75"])
        self.assertEqual(rows[2], ["K", "1", "2,00", "2,00"])
        self.assertEqual(rows[3], ["TOTAL", "", "", "50,12"])

    def test_text_keeps_points(self):
        self.assertIn("Total 2.46", run(order(("K", 1, 2.0))))


unittest.main()
