# scheduler

Small maintenance-job scheduler used by the ops tooling.

- `scheduler.models` — `Job`, `Daily`/`Weekly`/`Monthly`, `Occurrence`.
- `scheduler.calendar` — IANA zone loading and local wall-clock helpers.
- `scheduler.planner` — `expand()` turns a job into occurrences for a window.
- `scheduler.storage` — in-memory store for planned occurrences.

Run the tests with:

```sh
python3 -m unittest discover -s tests -q
```
