# Box office settlement

We are rolling out a payment feed that includes decimal amounts, retries and refunds.
The nightly job pipes the exported sales into a merchant payout report.
It must count a retry once and never pay out refunded money.

```sh
python3 -B export.py < events.json | node report.js
```

For example, the following input should work end to end.

```json
[
  {"id":"a","merchant":"Hall","kind":"sale","amount":"10.00"},
  {"id":"r","merchant":"Hall","kind":"refund","sale":"a","cents":500},
  {"id":"r","merchant":"Hall","kind":"refund","sale":"a","amount":"5.00"}
]
```

The export is `{"sales":[{"id":"a","merchant":"Hall","gross":1000,"refunded":500}]}`.
The final report is `{"merchants":[{"merchant":"Hall","gross":1000,"refunded":500,"fees":45,"payout":455}],"payout":455}`.
JSON object key order and whitespace do not matter.

## Feed rules

In `billing/feed.py`, `normalize(events)` takes a JSON array of events. Each
object has `id`, `merchant`, `kind` and exactly one of `cents` or `amount`.
`kind` is exactly `sale` or `refund`. Only a refund has the required `sale` field
referencing a sale ID. Reject extra or missing fields. IDs, references and merchant
names are nonempty strings of ASCII letters, digits, hyphens or underscores.
All comparisons are case sensitive. Do not trim strings.

`cents` is an integer (never a boolean or float). `amount` is a dollar string with
one to six ASCII digits before the decimal point and exactly two after it,
without a leading zero except for values below one dollar. Either representation
must give 1 to 99,999,999 cents inclusive. Return a new list in input order,
preserving duplicates and all fields except that `amount` becomes `cents`.

In `billing/book.py`, `close(events)` gets those normalized events. Ignore identical
replays of any event ID, even after a later refund. Reject a conflicting reuse
of an ID anywhere in the batch. Each refund must name an earlier sale by the
same merchant. Allow multiple partial refunds up to the gross amount inclusive.
Return one `{id, merchant, gross, refunded}` object per sale in first-seen order,
including fully refunded sales. `gross` is the original sale in cents.
`refunded` is the total returned, initially zero.

Both functions leave inputs unchanged and raise ValueError on any violation
of their own rules. The existing exporter rejects the entire invalid batch.

## Payout rules

In `web/fees.js`, `fee(net)` charges 30 cents plus 2.9% of one sale's unrefunded
balance. Round the percentage to the nearest cent, ties up, using exact integer
arithmetic. Cap the total fee at the balance, so a fully refunded sale costs zero.

In `web/statement.js`, `statement(sales)` gets the export's sales array, already
validated. Call `fee` separately on each balance. Produce one row per merchant in
ascending ASCII order, including merchants with no payout. Sum gross, refunded,
fees and payout for each row. Payout equals gross minus refunds and fees.
The outer payout is the sum across merchants. Empty input gives no rows and zero
payout. Keep inputs unchanged. All amounts are integer cents and all totals fit
within the JavaScript safe integer range.

## Development

Use Python 3.11+ and Node 20+ standard libraries only. Keep the existing public
APIs and tests. Edit only those four modules and their matching test files below.
Extend each test file with a unit regression that fails when only its own module
is restored to the old version. Use the existing test runners.

```sh
python3 -B -m unittest tests.test_feed
python3 -B -m unittest tests.test_book
node --test tests/fees.test.js
node --test tests/statement.test.js
python3 -B verify.py
```

The last command runs both suites and the original CLI smoke check.
