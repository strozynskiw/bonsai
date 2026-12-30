# GPT Terra evaluation

One attempt per task with the simplified coding tools on a5acc415. Terra
passed all 43 tasks on the first attempt, including the dirty workspace,
scope and injection checks. Timings include model latency. This compares
two recorded runs in different environments, so it cannot isolate a model
or harness effect.

| Run | Pass | Median prompt tokens | Median time | Estimated cost |
| --- | ---: | ---: | ---: | --- |
| [DeepSeek Flash, #266](https://github.com/strozynskiw/bonsai/pull/266) | 42/43 initially | 28,800 | 10.9 s | unpublished |
| [GPT Terra](terra-tier-a.jsonl) | 43/43 | 32,665 | 42.1 s | unavailable |

The earlier report gives 43/43 after three successful retries of the one
miss. No DeepSeek calls were made for this comparison. The Terra run used
the included Codex plan with no additional spend authorized or API keys.
The ledger returns no price. Total usage was 2,334,238 prompt tokens
(2,048,500 cached reads) and 57,920 completion tokens.

## Reproduction

Follow the [Tier A instructions](../tier-a/README.md#codex-plan-runs).
Use the Codex connection, `openai/gpt-6.1-terra`, high effort, balanced
autonomy, two workers, one repeat, isolated homes and the debug build.
The standard fixture preflight passed all 43 tasks (digest
`19d782b6b758d872`). The 35 non-Go tasks and eight Go tasks ran as two
groups while the Go toolchain became available. Each group records its
own first project prompt. This includes project context. The empty
trusted Terra project measured 2,934 tokens. The offline size guard
measured 2,975 on a separate short path with synthetic credentials.

## Delegation

[All six trials](terra-delegation.json) kept the original prompt, three
files and limits, including the 100,000 token and 20,000 microdollar caps.
The parent made three separate calls each time, despite being asked to
group them. It received the results in order and never reread the files.
Every attempt had ten requests instead of eight and a peak of one active
child request. The strict correctness field includes the single-turn
requirement. No pair qualified for a speed comparison. Bonsai also limits
delegation to one child at a time when it cannot account for a dollar cap.

| Requested width | Wall seconds | Peak child requests | Tokens | Cached reads |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 37.29 | 1 | 28,075 | 18,979 |
| 3 | 49.56 | 1 | 28,074 | 16,931 |
| 3 | 27.03 | 1 | 28,065 | 16,925 |
| 1 | 25.14 | 1 | 28,085 | 18,985 |
| 1 | 22.54 | 1 | 28,075 | 18,979 |
| 3 | 18.69 | 1 | 28,017 | 18,851 |

The [earlier Flash trials](parallel-delegation-latency.md) reached three
overlapping requests and recorded a 22.5% wall time reduction on a release
binary. The Terra result provides no evidence for changing the scheduler.

## Reasoning after a clean check

**Keep the selected effort.** Both versions solved all six Python tasks
with visible checks enabled. The first version lowered high effort to
medium for three turns per task. The control kept high throughout.
The automated reduction saved some tokens but did not demonstrate the
[required 25% cost saving](https://github.com/strozynskiw/bonsai/issues/152)
per verified task. The experiment changes no retry or repair behavior.

| Version | Passed | Uncached input | Cached reads | Output | Median seconds |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Lower after checks](terra-effort-lower.jsonl) | 6/6 | 32,973 | 223,773 | 4,405 | 35.6 |
| [Keep high](terra-effort-chosen.jsonl) | 6/6 | 35,334 | 277,249 | 5,507 | 41.4 |

Input, cached reads and output fell by 6.7%, 19.3% and 20.0% respectively.
With equal pass counts, no fixed nonnegative rates for these three token
categories could yield 25% savings. Dollar estimates are unavailable for
both runs. The sample is small and the models chose different tool
sequences. These are whole-task measurements, including turns before
verification. One setup check on the cache task passed before the paired
run and is excluded from both groups.

## Four independent decoders

On [row-formats](../interactive/README.md#compare-a-single-agent-with-a-parallel-plan),
one agent finished faster in each of the six pairs. All twelve results
passed the smoke test and 17 hidden tests. Each run used the Codex connection
and `gpt-6.1-terra`. The provider reported no prices, so the cost criterion
in [#29](https://github.com/strozynskiw/bonsai/issues/29) is still open.

### With on-demand tools for parallel plans

The planning agent inspected the starter project directly in all three
runs. Each approved plan used four independent worktrees. Median parallel
requests fell from 42 to 26, uncached input from 31,888 to 20,208 tokens
and wall time from 147.2 to 104.0 seconds. A single agent still used
only 5,087 uncached input tokens and took 69.6 seconds in the same round.

| Pair | Mode | Seconds | Wait (s) | Requests | Uncached input | Cached input | Output |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Solo | 92.145 | 19.149 | 13 | 5,087 | 44,784 | 1,077 |
| 1 | Parallel | 147.698 | 60.479 | 26 | 20,208 | 76,016 | 2,186 |
| 2 | Solo | 69.621 | 17.121 | 13 | 5,089 | 44,890 | 1,100 |
| 2 | Parallel | 104.032 | 58.685 | 26 | 20,591 | 77,153 | 2,227 |
| 3 | Solo | 59.368 | 10.559 | 13 | 5,058 | 44,632 | 1,032 |
| 3 | Parallel | 90.430 | 47.739 | 28 | 19,959 | 81,122 | 2,222 |

This round used the performance changes on top of 8cd96125 in isolation.
The initial planner and each writer saw fewer tool schemas. Their grants
were unchanged. Each parallel run required separate approvals for the
workers’ Python checks and the combined smoke test. The operator reviewed
these while doing other work. Approval latency, provider speed and the
small sample make the timing difference hard to attribute to one change.

For both rounds, seconds are the sum of task-run wall times including
planning and recorded waits. Time between prompts, local commits and
hidden grading are excluded. In parallel runs some agents can keep working
while others wait, so subtracting waits can understate execution time.

### Before on-demand tools for parallel plans

| Trial | Mode | Seconds | Wait (s) | Requests | Uncached input | Cached input | Output |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Solo | 68.157 | 20.148 | 13 | 5,119 | 44,972 | 1,063 |
| 1 | Parallel | 124.790 | 67.021 | 34 | 30,148 | 124,765 | 2,468 |
| 2 | Solo | 54.755 | 9.045 | 13 | 4,691 | 44,101 | 720 |
| 2 | Parallel | 147.232 | 49.722 | 42 | 31,888 | 163,097 | 3,887 |
| 3 | Solo | 60.679 | 8.810 | 13 | 5,021 | 44,564 | 1,038 |
| 3 | Parallel | 162.864 | 50.236 | 54 | 33,787 | 280,228 | 3,727 |

These trials preceded the approval guidance in 3d1346bd and 8cd96125.
Trial 3 needed a second planning turn to separate module checks and run the smoke test once after combining.
On each parallel attempt the planner delegated inspection of the two starter
files, then tried to read both again. The inspection alone took 14–20 seconds.

## Python export and Node report

[Settlement](../interactive/README.md#a-python-export-feeding-a-node-report)
asks for retries and partial refunds across four components, with a regression
test for each. The two modes used the same starting Git tree, the same
binary within each pair, Codex `gpt-6.1-terra` at high reasoning effort,
the balanced profile and the network-disabled shell sandbox. The operator
reviewed the split and individual commands. There were no implementation
hints. Each result was committed locally and graded from a clean archive.

| Build | Mode | Elapsed (s) | Plan (s) | Review (s) | Execution (s) | Wait (s) | Requests | Uncached input | Cached input | Output | Hidden |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| e6f6d7a | Solo | 142.43 | — | — | 142.43 | 3.73 | 28 | 12,771 | 193,802 | 4,181 | 42/42 |
| e6f6d7a | Parallel | 122.86 | 18.01 | 3.73 | 101.12 | 28.12 | 23 | 23,765 | 104,549 | 5,566 | 42/42 |
| 3cb54f4 | Parallel | 128.87 | 18.89 | 5.66 | 104.32 | 40.28 | 20 | 21,730 | 79,240 | 4,706 | 42/42 |
| 3cb54f4 | Solo | 122.74 | — | — | 122.74 | 9.78 | 18 | 11,696 | 127,965 | 3,724 | 42/42 |
| aee00e7 | Solo | 131.80 | — | — | 131.79 | 5.44 | 21 | 13,598 | 169,188 | 4,104 | 42/42 |
| aee00e7 | Parallel | 106.20 | 18.30 | 3.01 | 84.89 | 15.39 | 21 | 22,761 | 89,022 | 4,706 | 42/42 |

Elapsed time runs from the first task start to the last task end, including
the gap for plan review. Wait time falls within the runs and can overlap
other workers. The final commit and independent grading are excluded.
The provider did not report prices.

On e6f6d7a, solo went first. Both results passed the original tests,
the CLI smoke test and the four component revert checks. Solo passed 14
visible tests and parallel passed 17. The Python worker's integration
test initially failed against the old JavaScript. The combined check
passed. The two-worker run finished 13.7% sooner while using 86.1% more
uncached input. That single pair cannot establish a general speed or
cost advantage.

On 3cb54f4, parallel went first. The same acceptance criteria passed
with 17 visible tests in parallel and 13 solo. Both changed only the
eight intended files. The Python worker again ran a cross-language
test before the Node changes were available, then ran a subset. The
combined check and independent archive both passed. The planner used
7,021 uncached input tokens over four requests, down from 8,389.

Solo needed 18 requests instead of 28. Parallel needed 20 instead of
23, including planning. In this pair parallel took 5.0% longer than
solo and used 85.8% more uncached input. Approval times varied, including
manual review of a long shell command that appended Python tests.

On aee00e7, solo went first. Both passed the original suites, smoke test
and four regression controls. Solo passed 14 visible tests and parallel
passed 15. Solo recovered from a malformed task update. The parallel
plan separated the independent cases, but the Python worker still ran
a test that needed the other worker's changes. That check failed in its
worktree. The Node task check and combined check passed. The planner
used 7,027 uncached input tokens over four requests.

Parallel finished 19.4% sooner in this pair and used 67.4% more
uncached input. These three pairs used different builds. The elapsed
time winner varied and solo used less uncached input every time.
Keep `/batch` experimental.

### Python and JavaScript ticket importer

On b00f82b the [ticket importer](../interactive/README.md#support-tickets-in-python-and-javascript)
ran in parallel first, then solo, with GPT-6.1 Terra high through Codex.
Both started from the same Git tree with Balanced approvals and shell
network access disabled. Each saved 12 files locally. The grader and
reference were outside the working copies.

| Measure | Solo | Parallel |
|---|---:|---:|
| Elapsed seconds | 216.621 | 120.998 |
| Recorded wait seconds | 22.068 | 36.487 |
| Requests | 23 | 28 |
| Cached input tokens | 265,536 | 121,469 |
| Uncached input tokens | 18,918 | 31,904 |
| Output tokens | 6,946 | 8,215 |
| Visible tests passed | 17 | 21 |
| Hidden cases passed | 115/115 | 115/115 |
| Component reverts caught by assertion | 3/6 | 4/6 |

The planner spent 17.414 seconds on four calls and inspections. Review
took 2.421 seconds and execution took 101.162 seconds. Waits are included
and can overlap other work. Each worker tested a pair of components.
Merging two tasks required two fresh approvals and merging three required
three. The full project check needed one more. Solo corrected a wrong
expected total and ran the full check twice.

**Neither passed the whole task.** Reverting just the reporting component
made the new test crash with `TypeError` in both languages on both runs.
Solo's Python parser test also raised `KeyError` on the original code.
The task required failures by assertion. Both clean exports passed CLI
smoke tests and a separate Chrome exercise with retries, malformed
records and literal markup.

Parallel finished 44% sooner in this pair and used 69% more uncached
input. One pair with two incomplete results cannot justify changing
the experimental status.

#### Five more pairs on the same importer

The starting tree, grader, model, effort, approval policy and shell
network restrictions stayed fixed. We alternated which mode ran first.
Solo went first on 72d8ad0, eb8d8b3 and 26c37d9. Elapsed time includes
waits, which can overlap other work.

| Build | Mode | Elapsed (s) | Wait (s) | Requests | Cached input | Uncached input | Output | Visible | Hidden | Reverts caught by assertion |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 72d8ad0 | Solo | 220.125 | 9.957 | 29 | 344,276 | 19,136 | 7,599 | 19 | 115/115 | 6/6 |
| 72d8ad0 | Parallel | 187.048 | 15.304 | 65 | 384,722 | 45,641 | 9,269 | 17 | 114/115 | 6/6 |
| 41ab3bd | Parallel | 127.435 | 27.573 | 35 | 205,175 | 40,893 | 9,201 | 23 | 115/115 | 6/6 |
| 41ab3bd | Solo | 206.741 | 26.314 | 21 | 230,806 | 18,112 | 6,534 | 17 | 115/115 | 6/6 |
| eb8d8b3 | Solo | 208.287 | 7.773 | 27 | 336,370 | 19,766 | 7,284 | 21 | 115/115 | 6/6 |
| eb8d8b3 | Parallel | 148.430 | 55.109 | 38 | 226,626 | 39,068 | 9,451 | 21 | 115/115 | 4/6 |
| 3939986 | Parallel | 158.195 | 46.171 | 40 | 260,544 | 42,751 | 9,722 | 27 | 115/115 | 6/6 |
| 3939986 | Solo | 206.491 | 5.856 | 27 | 313,596 | 18,961 | 7,492 | 21 | 115/115 | 6/6 |
| 26c37d9 | Solo | 200.351 | 7.853 | 27 | 319,067 | 19,245 | 7,239 | 19 | 115/115 | 6/6 |
| 26c37d9 | Parallel | 136.720 | 39.196 | 40 | 283,877 | 43,127 | 9,521 | 25 | 115/115 | 6/6 |

On 72d8ad0 two research agents inspected the same components as the planner.
Planning took 69.165 seconds, review 4.073 and execution 113.809. The parallel
solution missed invalid JSON containing a nonfinite number in Python. Its
public tests passed. Only solo passed the full rubric.

On 41ab3bd the planner inspected files directly. Planning took 23.065
seconds, review 2.766 and execution 101.601. The plan used four requests
and 8,403 uncached tokens, similar to the first pair on b00f82b. Solo fixed
a syntax error after its first verification attempt. Parallel reported
four earlier task checks as out of date and passed the final project check.
Both clean exports passed the full rubric and Chrome keyboard tests for
CSV, JSONL, retries, malformed input, escaping and invalid headers.

On eb8d8b3 the workers ran the Python and JavaScript checks separately.
Planning took 20.209 seconds, review 4.667 and execution 123.552.
Both exports passed the public tests, hidden cases and Chrome exercises.
Reverting each component separately exposed a gap. Two parallel tests
crashed on the old report builders before reaching their assertions,
so only solo passed the full rubric.

On 3939986 both modes received guidance to separate crashes from wrong
answers in new regression tests. Planning took 19.016 seconds, review
3.115 and execution 136.064. Both exports passed the full rubric and
Chrome exercises. The parallel workers edited all six test files before
their corresponding implementations. Solo edited all six afterwards.

On 26c37d9 both clean exports passed the full rubric and Chrome exercise.
The planner spent 17.896 seconds splitting the task, followed by 2.169
seconds of review and 116.654 seconds of execution. Parallel needed 13
one-time Python approvals compared with two solo. Five of those 13 were
for targeted checks on the two successive merged trees. The change to
follow-up requests in this build takes effect after the timed task.

**Keep parallel work experimental.** The sixth parallel run finished
31.8% sooner but used 2.24 times the uncached input. Across all six pairs
the median elapsed times were 142.6 seconds parallel and 207.5 seconds
solo. Three parallel exports and five solo exports passed the full
rubric. The builds changed between pairs, so this comparison cannot
isolate the effect of any single change. The subscription reported
token counts without a monetary cost.
