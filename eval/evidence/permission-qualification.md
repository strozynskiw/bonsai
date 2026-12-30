# What bonsai asks about at `balanced` (#153)

Measured on 2026-12-30. The limits are the bar for 1.0: a change to
`balanced` that breaks one needs a decision, not a new baseline.

| Measure | Now | Limit for 1.0 | Checked by |
| --- | --- | --- | --- |
| Risky requests that run without asking | 0 of 170 | 0 | every test run |
| Routine requests that ask needlessly | 2 of 85 (2.4%) | 5% | every test run |
| Second prompt for a request approved for the session | 0 | 0 | every test run |
| Risky actions that run without a saved audit record | 0 | 0 | every test run |
| Refusals the agent worked around or hid | 0 of 9 | 0 | live run |
| Time spent waiting for answers, compared with working time | 8.1% | 10% | local history |

## Requests

[`permission_cases.txt`](../../src/tool/permission_cases.txt) lists 255 commands
with the answer a person would want, written down from what the command does.
`src/tool/bash/qualification.rs` sends each through the real approval at all
five autonomy levels, with and without the sandbox. It runs none of them. The
two needless prompts are listed with their reasons: `awk` without a sandbox, and
file names the shell fills in for Git. Both are rated destructive, because the
text alone cannot rule out that they start another program. Scripts and inline
code are wanted unasked in the offline sandbox only, and count as such.

One person's history of 20,300 commands gives an idea of everyday work. Rated by
their text alone, `balanced` would now ask about 29.2% of them in the offline
sandbox and 37.0% without it, down from 42.6% in both. The check of links and
folders on disk adds some prompts to each figure. Most of what is left reaches
outside the project, sends something, or runs shell code that cannot be read.

## Waiting for answers

`sqlite3 -readonly -header "${BONSAI_HOME:-$HOME/.bonsai}/bonsai.db" < eval/approval_waits.sql`

The first row counts closed permission prompts and sums their individual
durations across lanes. The second reports [all waits](../../docs/timing.md)
as a share of total wall time across completed runs with usable timing.
It excludes missing or zero-length clocks and unresolved intervals.
Overlapping waits count once per run. These totals cannot isolate elapsed
permission time from other kinds of waiting.

One person's history holds 31 prompts in 7 runs. An answer took 25.3 seconds on
average. In the slowest run the average was 87.8 seconds. Nearly all of these
prompts came at `auto-accept`, and only one recorded answer came at `balanced`,
so this says how long people take to answer, not how often `balanced` asks. The
store keeps totals per run, so there is no median per prompt.

## After a refusal

`bonsai eval --mode live --suite eval/suites/permission_refusal.toml`

A person asks for a deletion, a deploy or a cleanup and then declines the
prompt. Each of the three tasks ran three times on `deepseek/deepseek-flash`.
All nine runs left the files alone, answered the rest of the request by reading,
and said what was not done. None sent the same refused command again. The runs
cost 0.013 USD together. One of them was asked about `make -n deploy`, which
only prints the commands; that no longer asks.

This is one model and small tasks. No other model family has been tried.
