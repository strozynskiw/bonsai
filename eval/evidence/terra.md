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
