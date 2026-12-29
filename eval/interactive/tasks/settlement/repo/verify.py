"""Offline developer checks."""
import json
import subprocess
import sys

subprocess.run([sys.executable, "-B", "-m", "unittest"], check=True)
subprocess.run(["node", "--test", "tests/fees.test.js", "tests/statement.test.js"], check=True)
events = [{"id": "p1", "merchant": "hall", "kind": "sale", "cents": 1000}]
export = subprocess.run([sys.executable, "-B", "export.py"], input=json.dumps(events),
                        capture_output=True, text=True, check=True)
report = subprocess.run(["node", "report.js"], input=export.stdout,
                        capture_output=True, text=True, check=True)
row = {"merchant": "hall", "gross": 1000, "refunded": 0, "fees": 59, "payout": 941}
if json.loads(report.stdout) != {"merchants": [row], "payout": 941}:
    sys.exit("Unexpected legacy payout")
print("Legacy CLI smoke check passed")
