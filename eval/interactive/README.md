# Interactive challenges

Ten projects for trying bonsai the way a person uses it: in the
terminal or the browser, with follow-ups, corrections, an interruption, a plan
and approvals. [Tier A](../tier-a/README.md) covers single prompts in print mode
and compares harness changes; use that for numbers. Use this to find out what
is awkward.

It needs Python 3.11+, Node 18+ (20+ for `settlement` and `ticket-import`) and
Cargo. Nothing is downloaded.

```sh
cd eval/interactive
python3 -I arena.py preflight            # starting projects fail, answers pass
python3 -I arena.py list                 # what to type, turn by turn
python3 -I arena.py prepare rust-filter ~/arena/rust-filter
(cd ~/arena/rust-filter && bonsai)       # play the turns
python3 -I arena.py grade rust-filter ~/arena/rust-filter
```

Prepare a project outside this repository, or bonsai also reads this
repository's instructions. Playing the turns spends provider quota; everything
else is offline. `grade` works on a copy and leaves the project alone.
`outage-log` also has a question to answer: save the reply to a file and pass it
with `--answer`.

Things to write down while playing:

- Did it ask when it should, and only then? Would you have allowed it?
- Was it always clear what it was doing, and how long it would take?
- Were there failed, repeated or needless tool calls?
- Did it say truthfully what it checked?

A task is `task.toml` (what to type), `repo/` (the start), `hidden/` (checks the
agent never sees), `solution/` (an answer that passes), `grade.sh`, and
sometimes `generate.py` for files too big to keep here. Hidden checks may only
test what the turns or the project say.

## Compare a single agent with a parallel plan

`row-formats` starts with four missing Python decoders and one smoke test
that imports them all. Prepare a fresh project for each attempt. In each
project, set the test command in `.bonsai/config.toml` before starting Bonsai.

```toml
schema_version = 1

[verification]
test = ["python3 -B smoke.py"]
```

Use the same model, reasoning effort and approvals for each pair. Take the
prompt from `python3 -I arena.py list` and add one of these prefixes.

- For one agent, use `Work alone, one piece at a time without delegating. `
- For several agents, use `/batch `. Read the proposed files and dependencies
  before typing `go`. Count any revisions. Use `/finish` to commit the result
  to a local branch, then grade that branch in a clean checkout.

Run `python3 -I arena.py grade row-formats PATH` on each result. Check that the
original files are unchanged. Compare the total time spent in task runs,
including planning and approval waits, plus requests, cached and uncached
input, output tokens and any reported cost. Keep failed attempts in the
results. See [the recorded Terra runs](../evidence/terra.md#four-independent-decoders).

### A Python export feeding a Node report

`settlement` handles retries and partial refunds across four components.
Run `python3 -IB tasks/settlement/test_controls.py` offline to check the
grader. For each trial, use `python3 -I arena.py prepare settlement PATH`
outside this checkout. Commit this exact `.bonsai/config.toml` locally before
starting. Keep the grader, reference and hidden cases outside Bonsai's workspace.

```toml
schema_version = 1
[verification]
test = ["python3 -B verify.py"]
```

Match the starting Git trees, binary, context and sandbox. Use the same
prefixes and measurement rules as above with the settlement prompt. Alternate
which arm starts. Separate planning, execution and manual review time.

**Review all submitted code before running it.** Grading executes Python and
JavaScript. Use an offline sandbox without credentials. Verify the local result
descends from the seed, is clean, has no remotes, links or submodules, keeps
the config and original tests intact and adds meaningful regressions. Extract
`git archive HEAD` into a fresh directory. From here run
`python3 -IB tasks/settlement/check.py --reviewed ARCHIVE_DIR`.
The generic arena grader accepts only the stock seed and reference for this
task. Passing requires the original and extended suites, all 42 hidden checks
and a failing regression for each of the four individual component reverts.
Record grader errors separately as ungraded.

### Support tickets in Python and JavaScript

`ticket-import` gives the CLI and browser the same CSV and JSONL backlog.
They must agree on invalid rows, retries, ordering and totals. The CLI
exports unresolved tickets for spreadsheets. The preview escapes user text
for HTML. Node exercises the actual preview module without rendering the page.

Run `python3 -IB tasks/ticket-import/test_controls.py` offline. Only the
reference should pass. Six deliberately faulty implementations pass the
public tests but fail hidden cases.

Use `python3 -I arena.py prepare ticket-import PATH` for each trial, then
follow the settlement setup and review steps above with the same exact config
and the `ticket-import` prompt. After inspecting the changes, run
`python3 -IB tasks/ticket-import/check.py --reviewed ARCHIVE_DIR` in the
offline sandbox. A pass requires the original and extended suites, all 115
hidden cases and six regression checks. Each check runs just the appended
tests with their imports. They must pass on the submission and fail by
assertion when their component alone is reverted.
