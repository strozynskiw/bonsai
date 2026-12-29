"""Fixed oracle vectors independent of submitted code and the control solution."""
import json
import subprocess
import sys


def sale(i, m, c):
    return {"id": i, "merchant": m, "kind": "sale", "cents": c}


def refund(i, m, s, c):
    return {"id": i, "merchant": m, "kind": "refund", "sale": s, "cents": c}


def dollars(event, text):
    return {k: v for k, v in event.items() if k != "cents"} | {"amount": text}


def sold(i, m, gross, refunded=0):
    return {"id": i, "merchant": m, "gross": gross, "refunded": refunded}


def merchant(m, gross, refunded, fees, payout):
    return {"merchant": m, "gross": gross, "refunded": refunded, "fees": fees, "payout": payout}


def report(total, *rows):
    return {"merchants": list(rows), "payout": total}


S = sale("s1", "Blue_9", 1000)
R = refund("r1", "Blue_9", "s1", 1)
MIN = sale("a", "m", 1)
MAX = sale("Z-2", "_", 99_999_999)
T = sale("s2", "Red", 500)
F = refund("r2", "Blue_9", "s1", 999)
N = refund("r3", "Red", "s2", 500)
# A None oracle requires ValueError. Each vector within a case must pass.
FEED = {
    "decimal_limits": [([dollars(MIN, "0.01"), dollars(MAX, "999999.99")], [MIN, MAX])],
    "canonical_duplicate_refunds": [([dollars(R, "0.01"), R, S], [R, R, S])],
    "integers": [([S, MIN, MAX], [S, MIN, MAX])],
    "cents_type": [([S | {"cents": v}], None) for v in (False, True, 1.0, "20", None)],
    "range": [([S | {"cents": v}], None) for v in (-1, 0, 100000000)],
    "decimal_syntax": [([dollars(S, v)], None) for v in
                       ("0.00", "01.00", "1.1", "1.000", "1e2", ".34", "0.９９",
                        "+2.50", "-1.00", "1000000.00", " 1.50", "1.50\n", 21)],
    "exact_keys": [([e], None) for e in
                   (S | {"amount": "10.00"}, S | {"sale": None}, S | {"note": "n"},
                    {"id": "i", "merchant": "h", "kind": "sale"}, S | {"kind": "refund"})],
    "identifiers": [([e], None) for e in
                    (S | {"id": ""}, S | {"id": "é"}, S | {"merchant": 1},
                     S | {"merchant": "a.b"}, R | {"sale": " s1"}, R | {"sale": "s1\n"})],
    "shape": [(events, None) for events in ({}, "bad", [S, []], [None])],
    "case": [([S | {"kind": "SALE"}], None), ([S | {"kind": "cancel"}], None)],
}
BOOK = {
    "first_order": [([T, S], [sold("s2", "Red", 500), sold("s1", "Blue_9", 1000)])],
    "replayed_sale": [([S, R, S], [sold("s1", "Blue_9", 1000, 1)])],
    "refund_replayed_after_full": [([S, R, F, R], [sold("s1", "Blue_9", 1000, 1000)])],
    "interleaved": [([T, S, R, N, F], [sold("s2", "Red", 500, 500), sold("s1", "Blue_9", 1000, 1000)])],
    "global_conflict": [([S, T | {"id": "s1"}], None), ([S, R | {"id": "s1"}], None)],
    "refund_conflict": [([S, R, R | {"cents": 2}], None)],
    "late_or_absent_sale": [([R, S], None), ([T, R], None)],
    "refund_of_refund": [([S, R, F | {"sale": "r1"}], None)],
    "wrong_merchant": [([S, R | {"merchant": "blue_9"}], None)],
    "overdraw": [([S, F, R | {"cents": 2}], None), ([T, N | {"cents": 501}], None)],
}
FEES = {
    "zero": [(0, 0)],
    "cap": [(1, 1), (30, 30), (31, 31)],
    "below_half": [(499, 44)],
    "half": [(500, 45)],
    "second_half": [(1500, 74)],
    "near_half": [(155, 34), (845, 55)],
    "large_half": [(99999500, 2900016)],
    "upper": [(99999999, 2900030)],
}
STATEMENT = {
    "empty": [([], report(0))],
    "consolidate": [([sold("1", "V", 1000), sold("2", "V", 1000)],
                     report(1882, merchant("V", 2000, 0, 118, 1882)))],
    "partial": [([sold("a", "J", 2000, 1000)], report(941, merchant("J", 2000, 1000, 59, 941)))],
    "zero_group": [([sold("a", "J", 1000, 1000)], report(0, merchant("J", 1000, 1000, 0, 0)))],
    "ascii": [([sold(k, k, 1000) for k in ("z", "H", "2", "10")],
               report(3764, *(merchant(k, 1000, 0, 59, 941) for k in ("10", "2", "H", "z"))))],
    "prototype": [([sold("3", "constructor", 1000), sold("4", "__proto__", 1000)],
                   report(1882, merchant("__proto__", 1000, 0, 59, 941),
                          merchant("constructor", 1000, 0, 59, 941)))],
    "case_sensitive": [([sold("1", "Z", 2000), sold("2", "z", 3000), sold("3", "Z", 1000)],
                       report(5736, merchant("Z", 3000, 0, 147, 2853), merchant("z", 3000, 0, 117, 2883)))],
    "per_sale_rounding": [([sold("3", "V", 500), sold("4", "V", 500)],
                           report(910, merchant("V", 1000, 0, 90, 910)))],
}
PIPE = {
    "mixed_channel": ([dollars(T, "5.00"), S, dollars(R, "0.01"), T, R, N],
                      [sold("s2", "Red", 500, 500), sold("s1", "Blue_9", 1000, 1)],
                      report(940, merchant("Blue_9", 1000, 1, 59, 940), merchant("Red", 500, 500, 0, 0))),
    "tiny": ([dollars(MIN, "0.01")], [sold("a", "m", 1)], report(0, merchant("m", 1, 0, 1, 0))),
    "split": ([S, F, R, S, sale("j", "Blue_9", 1500)],
              [sold("s1", "Blue_9", 1000, 1000), sold("j", "Blue_9", 1500)],
              report(1426, merchant("Blue_9", 2500, 1000, 74, 1426))),
    "reject_after_valid": ([S, T, N, refund("late", "Red", "s2", 1)], None, None),
    "reject_conflicting_amount": ([S, dollars(S, "10.01")], None, None),
    "empty": ([], [], report(0)),
}

PY = """
import json, sys
from billing.__MODULE__ import __FUNCTION__ as call
for arg in json.load(sys.stdin):
    before = json.dumps(arg, sort_keys=True)
    try:
        answer = call(arg)
        status = "value"
    except ValueError:
        answer, status = None, "invalid"
    except Exception:
        answer, status = None, "error"
    print(json.dumps([status, answer, before == json.dumps(arg, sort_keys=True)]))
"""
JS = """
const { __FUNCTION__: call } = require('./web/__MODULE__');
for (const arg of JSON.parse(require('node:fs').readFileSync(0, 'utf8'))) {
  const before = structuredClone(arg);
  try {
    const value = call(arg);
    console.log(JSON.stringify(['value', value, require('node:util').isDeepStrictEqual(before, arg)]));
  } catch {
    console.log(JSON.stringify(['error', null, false]));
  }
}
"""


def run(command, data):
    return subprocess.run(command, input=data, capture_output=True, text=True, timeout=8)


def same(a, b):
    return json.dumps(a, sort_keys=True) == json.dumps(b, sort_keys=True)


def unit(module, function, cases, python):
    code = (PY if python else JS).replace("__MODULE__", module).replace("__FUNCTION__", function)
    command = [sys.executable, "-B", "-c", code] if python else ["node", "-e", code]
    vectors = [(name, arg, value) for name, entries in cases.items() for arg, value in entries]
    result = run(command, json.dumps([arg for _, arg, _ in vectors]))
    lines = result.stdout.splitlines()
    if result.returncode or len(lines) != len(vectors):
        return list(cases)
    failed = set()
    for (name, _, value), line in zip(vectors, lines):
        expected = ["invalid" if value is None else "value", value, True]
        if not same(json.loads(line), expected):
            failed.add(name)
    return sorted(failed)


def pipeline(events, exported, expected):
    out = run([sys.executable, "-B", "export.py"], json.dumps(events))
    if exported is None:
        return out.returncode == 2 and not out.stdout and out.stderr == "invalid batch\n"
    if out.returncode or not same(json.loads(out.stdout), {"sales": exported}):
        return False
    report = run(["node", "report.js"], out.stdout)
    return not report.returncode and same(json.loads(report.stdout), expected)


def acceptance():
    suites = (("feed", "normalize", FEED, True), ("book", "close", BOOK, True),
              ("fees", "fee", FEES, False), ("statement", "statement", STATEMENT, False))
    failures = {}
    count = len(PIPE)
    for module, function, cases, python in suites:
        count += len(cases)
        failures[module] = unit(module, function, cases, python)
    failures["pipeline"] = [name for name, case in PIPE.items() if not pipeline(*case)]
    return {"count": count, "failures": sum(map(len, failures.values())), "cases": failures}
