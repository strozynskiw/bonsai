# Support desk imports

The support team needs the offline importer and the browser preview to agree
before uploading a backlog. Keep this usable offline with Python 3.11+ and
standard browser JavaScript (Node 20+ for tests). No packages or subprocess
bridges between the implementations.

Run `python3 -B tickets.py csv < intake.csv` or replace csv with jsonl. The
normal result is one JSON report. Add `--unresolved` to print the assignment CSV.
The browser's existing `preview(format, text)` returns `{report, html}`.
Existing wrappers own file reading, error handling and browser wiring.

## Input

Both records modules expose `parse(format, text)` returning an array/list.
Input is UTF-8 Unicode text, optionally with one initial BOM. Remove that BOM.
The five required names are id, title, priority, status and minutes.

* CSV starts with a header containing each required name exactly once in any
  order. Header names are case-sensitive, untrimmed and must all be nonempty
  and distinct. Keep any extra columns. Commas and LF or CRLF delimiters,
  including a final record without a newline. Double-quote fields containing
  commas, quotes or newlines. Use "" inside a quoted field for a literal quote.
  Normalize embedded CRLF to LF. No bare CR in input. Preserve field spaces.
  Skip empty physical lines outside quoted fields, including before the header.
  An empty field or a line of spaces is data. Wrong-width rows become null.
  An unmatched or misplaced quote or characters after a closing quote before
  a delimiter are fatal bad_csv. Missing or invalid header is fatal bad_header.
* JSONL has one JSON value per LF or CRLF line. Skip blank lines (spaces and
  tabs count as blank). Invalid JSON and non-object values become null. Keep
  objects unchanged, including extra keys. No multiline JSON values.
* Use None for null in Python. A fatal error throws ValueError(code) in Python
  or Error(code) in JS. No partial result. Only csv and jsonl are supplied.
  Inputs are Unicode scalar text. JSON numbers are finite and in safe range.
  Assign record numbers starting at 1 after skipping blank lines and the CSV
  header. A multiline CSV record counts once, as does each null.

## Report

Both report modules expose `build(records)`. Don't mutate the input. Return
exactly {tickets, errors, totals}. A ticket has only the five required fields.
Each error is {record, reason}. Use the first applicable reason in this order.

1. record for a null. Otherwise validate the five fields in the order below.
   Missing, non-string (including numeric JSON minutes) or invalid values use
   the corresponding field name as the reason. Trim only ASCII space and tab
   at both ends of all strings, plus CR and LF on title. Ignore extra fields.
2. id is ASCII T- followed by 1 to 9 ASCII digits, no leading zero. Accept
   lowercase t and normalize to uppercase.
3. title has 1–160 Unicode code points after trimming and converting CRLF to LF.
   Preserve internal whitespace, punctuation and case.
4. priority is urgent, high, normal or low. status is open, pending or resolved.
   Both accept ASCII mixed case, emitted as lowercase.
5. minutes is a string of ASCII digits for a whole number from 0 to 10080,
   no sign or leading zeros except "0". Emit an integer.
6. First valid occurrence of an ID wins. Each later identical normalized ticket
   adds one replay, no error. A differing valid repeat is an error with reason
   duplicate. Invalid rows never reserve IDs. Never replace an accepted ticket.

Order tickets by priority as above, then numeric ID ascending. Order errors by
input. totals contains exactly {received, accepted, rejected, replayed, minutes,
byStatus}. received counts all records, accepted counts winning tickets,
rejected counts errors, minutes sums winning minutes including resolved.
byStatus has all three status keys and accepted counts, including zeros.

## Outputs

* Python `export.unresolved(report)` returns a CSV string with header
  `id,priority,title,minutes` even if empty. Include only open and pending
  tickets, in report order. Standard minimal CSV quoting, LF record endings,
  final LF. Prefix titles beginning with =, +, - or @ with one apostrophe to
  protect spreadsheet users. Do not change the report or other output.
* JS `view.render(report)` returns the exact HTML fragment below for the
  existing page. Concatenate with no whitespace between tags. Use decimal
  numbers. In user text escape &, <, >, double and single quotes respectively
  as &amp; &lt; &gt; &quot; &#39; exactly once. Preserve internal newlines.
  Never interpolate raw markup. Keep empty lists and use the report's order.

```html
<p>1 accepted, 1 rejected, 1 replayed, 25 min</p><ol><li>T-2 (high, open, 25 min) Buy &amp; ship</li></ol><ul><li>Row 3: id</li></ul>
```

This example comes from these three records, in either format.

```csv
id,title,priority,status,minutes
t-2,Buy & ship,HIGH,open,25
 T-2 ,Buy & ship,high,open,25
09,Other,normal,pending,0
```

## Changes and tests

Modify only support/{records,report,export}.py, browser/{records,report,view}.mjs
and their six matching files in tests/. Append at least one new standalone
regression to each test file, after the unchanged contents. Use a new top-level
unittest.TestCase class or node:test case. The additions must run using only
the existing imports and their own code, pass on the fix, and fail by assertion
when that component alone is reverted. No skipped tests. The original cases
already expose gaps. Run `python3 -B verify.py` for the full check. Individual
examples are `python3 -B -m unittest tests.test_records` and
`node --test tests/records.test.mjs`.
