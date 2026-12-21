# Automatic compaction in local task history (#248)

**Keep the current thresholds for now.** Automatic compaction was rare across
sessions but clustered in long runs. The first request afterward typically
read far less from cache. By the second request the aggregate cached share
was back near its previous level. Moving the trigger earlier could repeat
that cost more often. A useful next test would compare the current policy
with a rewrite that preserves more of the prefix on the same long tasks,
holding provider, model and route fixed. Measure total cost through completion,
including summaries, and grade retained facts and rereads.

## Frequency

The local snapshot contains 419 task sessions with ledger activity spanning
2026-07-19 through 2026-12-18 UTC. Of these, 408 have parent turns and 399
have at least one with reported usage. The other sessions contribute to the
session count but give less evidence about frequency.

- **53 automatic events in 14 sessions** (3.3% of all tasks). Eight sessions
  compacted repeatedly. One accounted for 22 events. One manual event and one
  event without a recorded reason are excluded.
- There were 1.30 automatic events per 1,000 parent turns (40,728 turns).
  The 30 days ending at the last ledger entry had one event in 11,310 parent
  turns. The latest automatic event was on November 21. Workload and model
  mix vary over time, so this does not establish a policy improvement.
- All 53 events recorded a summary. The mean per-event ratio of remaining
  to prior estimated context was 53.8% (median 55.8%). Direct comparison of
  nonempty prefix hashes found 53 changes in 53 pairs, up from 52 reported
  in the original issue. The earlier snapshot was unavailable for comparison.

## What happened on the next two requests?

52 events in 13 sessions had three adjacent, comparable parent requests.
One event lacked a route fingerprint. One provider accounted for 51 of the
52 matches, so generalization to other providers is limited.

| Parent request | Measured input tokens | Cached share | Zero reads | Estimated USD across 52 requests | Mean USD |
| --- | ---: | ---: | ---: | ---: | ---: |
| Last before | 11,779,827 | 95.90% | 2 | 3.75 | 0.072 |
| First after | 6,764,285 | 13.29% | 14 | 16.74 | 0.322 |
| Second after | 6,859,298 | 95.64% | 0 | 2.27 | 0.044 |

Cached share fell on the first request in 50/52 cases and rose on the
second in 52/52. **38 first requests still read some cached input** despite
the prefix change. Removing the busiest session left 30 events with shares
of 96.91%, 14.79% and 95.58%. Excluding adjacent GC or episode rewrites
instead left 49 events with shares of 95.89%, 13.24% and 96.61%.

These are observed differences. Input size, output length and elapsed time
can change across requests. The difference in prices cannot tell us how
much the same tasks would have cost without compaction.

## Cost coverage

Bonsai estimates USD from token usage and the pricing schedule available
at request time. Provider invoices and subscription charges are unknown.

- Across all lanes, 48,078 of 48,334 turns reported usage, 186 were interrupted
  and 70 were missing usage. The 47,759 priced turns totaled **$1,065.52**.
  The remaining 575 have unknown cost. Parent turns account for $969.22.
- Across 48,025 turns with explicit cache counters, providers reported reading
  96.82% of measured input tokens from cache (97.22% on parent turns).
  For the 47,740 turns with both prices and explicit counters, the recorded
  estimate was $1,063.90. Pricing identical requests at full input rates
  gives $7,657.90. This hypothetical removes caching while keeping rewrites.
- **Hidden summaries** accounted for $9.91 across 39 priced calls. All 40
  calls with explicit counters recorded zero cached tokens on 4,033,080
  input tokens. Of 42 calls, one was unpriced with usage, one interrupted
  and one missing usage. Between the preceding parent turn and each matched
  event, the ledger contains 39 priced calls and one with missing usage in
  total. A summary being available does not imply a separate paid request.
- **Episode cards** used the same lane but a different rewrite tag.
  Their 127 priced calls totaled $2.53 out of 131 calls. Both categories
  are already included in the all-lane total.

## Reproduction for #256

Run `python3 -B eval/context_usage.py` from the repository root with Python
3 and SQLite JSON support. The [script](../context_usage.py) opens the current
schema at `$BONSAI_HOME/bonsai.db` (default `~/.bonsai/bonsai.db`) or
`--db PATH` read-only. Results depend on local history. It reads no messages,
tool arguments, file contents or session titles and emits aggregate JSON.

- Count automatic events by `compaction_events.repack_reason` in task sessions.
  Use the parent rewrite tag only to confirm the first turn following an event.
  Require strictly ordered timestamps, no intervening compaction, three
  completed calls with explicit cache usage and the same known provider,
  model and cache route. Never skip a missing turn to find a better match.
- Divide summed read tokens by summed measured input tokens from the final
  provider attempt. This excludes inferred zeros in the turn ledger and
  keeps explicit zeros. Prefix hashes are a separate local signal.
- Sum recorded turn costs once. Do not add session totals or retry attempts.
  On the compaction lane, `rewrite_kind=compaction` identifies hidden summary
  calls and `none` identifies card calls. These counts include work that may
  never have produced an applied rewrite.
- Use the [offline continuity suite](../README.md#context-continuity-under-pressure-248)
  for evidence retention and rereads. Aggregate usage cannot establish
  whether a live summary lost instructions.

## Decisions for the 0.9.0 review

Reproduce the following additional counts with the same snapshot.

```sh
sqlite3 -readonly -header "${BONSAI_HOME:-$HOME/.bonsai}/bonsai.db" < eval/context_pressure.sql
```

**1. Keep the pressure order.** Parent turns tagged with an episode rewrite
reclaimed 8,959,847 estimated tokens in 130 turns across 81 sessions. GC
reclaimed 2,962,765 in 153 turns across 33 sessions. Compaction reclaimed
6,974,919 in 55 turns across 15 sessions. All these recorded deltas were
positive. One pending rewrite tag can represent multiple operations and
does not establish which stage alone avoided compaction. Count automatic
events separately as above. Thirteen of the 14 sessions that compacted also
evicted episodes at some point. An eviction-only policy would leave tasks
without eligible history exposed. Putting summarization first risks paying
for a hidden call where GC alone suffices. The small-window probe below
demonstrates both the usefulness and the risk of that fallback.

**2. Keep the trigger and evaluate prefix preservation before changing it.**
The cache and price comparisons above give no evidence that earlier or
smaller rewrites save money over the whole task. Measure the first request
after each rewrite as well as cumulative cost. A lower token count alone
can hide higher cost.

**3. Keep the rolling-summary regression and improve file previews separately.**
The [mock matrix](../README.md#context-continuity-under-pressure-248) preserved
the goal and four requested fields through zero, one and three compactions
with no rereads. Its deliberately broken update finished normally but lost
all four fields. That control checks detection of silent loss. It does not
estimate live summary fidelity. The live test below found a different loss
before any summary ran. Track the runtime change in
[#280](https://github.com/strozynskiw/bonsai/issues/280).

**4. Retain the explicit topic signal.** Of 718 closes, 379 followed todo
completion, 209 size pressure, 114 a hard boundary and 16 a title change.
A size split can happen within one human task. These labels describe
mechanisms, with no human annotations to score semantic precision.
The title tool recorded 146 same-topic and 135 new-topic actions. Draft
replacement had 21 and 46 respectively. Both choices are used. A new-topic
choice can also initialize a title without closing an episode. Counting
the compact JSON property plus required entry in isolation with o200k_base
gives about 38 and 39 tokens respectively per exposed schema, before
provider formatting or caching. Keep the distinction without another
classifier call. In `/episodes` emphasize the reason, state and recall count.
In `/ctx` show token impact, retained evidence and how to restore the full
source. Avoid presenting a pressure split as a user-requested topic switch.

**5. Keep both recall and restoration.** Of 154 evicted episodes, 32 had
restored status, 14 had positive model recall counts and none had both.
There were 90 recall calls across 46,475 tool calls. The remaining 108
episodes had neither signal. That can mean the card sufficed or the
history was never needed. Restoration was more common after size splits
(16/46) than todo completion (15/106). Restored state can also reflect
repair. No causal link to a failed model recall can be inferred. For #256
grade the actual task and changed files independently of these counters.

**6. Keep full and SMOL defaults.** The 272k window accounts for 13,076
parent turns and 53 compaction tags, versus 26,176 turns and one tag at
1M. Window, provider and workload are confounded. At 272k the full profile
reserves 16k and starts GC at 192k and automatic compaction at 243.2k.
At 32,768 it reserves 8,192, leaving GC at 18,432 and compaction at about
23,347. SMOL reserves up to 2k (one eighth, minimum 512, capped by the
window), uses 70% and 85% of usable input and deterministic automatic
summaries. The ledger lacks a reliable per-turn SMOL label. This sample
does not justify reducing the response reserve or applying one profile's
thresholds to the other.

## Bounded live probe

This optional test uses an authorized Codex connection. The generator
creates a synthetic brief and five logs. Each log ends with a distinct
checkpoint. Only the grader and the files supply answers. Each run permits
12 logical turns, 15 attempts and 150 seconds per case. Inspect the actual
turns in each report because provider tool choices can vary.

```sh
python3 -B eval/context_live.py
cargo build --locked
for window in 272000 32768; do
  BONSAI_EVAL_CONTEXT_WINDOW_TOKENS=$window target/debug/bonsai eval \
    --mode live --provider codex --model gpt-6.1-sol --effort low \
    --suite target/eval/context-live/suite.toml \
    --out "target/eval/context-live/$window" --fail-on-task-failure
done
```

One pre-fix run per window on GPT-6.1 Sol, low effort, with episodes
disabled. Both read each file once with zero edits and zero compactions.

| Window | Fields | GC passes reclaiming tokens | Input tokens | Cache read share | Estimated USD | Time |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 272,000 | 9/9 | 0 | 82,188 | 70.3% | 0.056124 | 16.71 s |
| 32,768 | 7/9 | 2 | 71,435 | 38.1% | 0.093017 | 20.20 s |

The smaller window kept all four brief fields. It explicitly reported the
first two checkpoints as unavailable after GC reclaimed 3,570 and 3,573
estimated tokens. This is a failure of the requested task even though the
agent completed normally. These individual timings are descriptive only.

### File preview follow-up (#280)

Using the same 32,768-token command and fixture after splitting each old
read preview between the beginning and end, GPT-6.1 Sol recovered **9/9
fields in each of three runs**. Each had six reads, no rereads, two GC
rewrites, zero episode evictions and zero compactions.

| Run | Input tokens | Cached share | Estimated USD | Time |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 71,367 | 38.1% | 0.092591 | 16.51 s |
| 2 | 71,444 | 38.1% | 0.092967 | 19.98 s |
| 3 | 71,436 | 38.1% | 0.092951 | 20.08 s |

The change retained the file endings at roughly the same input cost.
The preview can still omit facts in the middle. Explicitly hidden and
superseded reads continue to omit evidence.

For the CPU check, run
`cargo test --locked --bin bonsai measure_context_gc_idle_preflight -- --ignored --nocapture`.
With 100 read exchanges and no controls, the median time for 30 maintenance
passes in the local test profile was 1.54 s before the early return. The
new path took less than 1 µs in each of three samples because it skips
all message scans. The timer dominates at that scale. This isolates
one part of preflight and cannot predict end-to-end provider latency.
