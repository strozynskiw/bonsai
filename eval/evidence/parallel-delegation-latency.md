# Where the latency varied in #144

Most of the variation occurred while waiting for DeepSeek Flash to return
output. Both serial and parallel trials showed this pattern. The evidence
supports keeping the current scheduler. It cannot distinguish provider
queueing, inference, or transport beyond the provider's HTTP edge.

## Original release trials

The [direct live comparison](parallel-delegation-deepseek-flash.json) used
the same release binary, three files and prompt in each run. Below, the
child column counts overlapping request intervals only once. The last column
subtracts parent and child request time from end-to-end CLI wall time. It
includes startup, tool work, dispatch and persistence outside those intervals.

| Trial | Width | CLI wall (ms) | Parent model (ms) | Child requests (ms) | Outside requests (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 4,835 | 1,481 | 3,234 | 120 |
| 2 | 3 | 3,100 | 1,384 | 1,636 | 80 |
| 3 | 3 | 3,746 | 2,138 | 1,521 | 87 |
| 4 | 1 | 5,191 | 2,036 | 3,019 | 136 |
| 5 | 1 | 5,002 | 1,710 | 3,166 | 126 |
| 6 | 3 | 11,659 | 5,876 | 5,695 | 88 |

All three parallel launches started their first child requests within
10–11 ms of each other. Of the 8,559 ms gap between the fastest and slowest
parallel runs, 8,551 ms fell inside model calls.

**Live latency comparison.** Against trial 1, the median parallel
trial saved 1,713 ms on child requests and 33 ms elsewhere, but the parent
model took 657 ms longer. The net saving was 1,089 ms (22.5%). Even removing
all 87 ms outside model calls from trial 3 would leave 3,659 ms. We track
this live result separately. The [offline three-scope benchmark](../README.md#three-scope-parallel-delegation-144)
sets the 30% release gate under controlled provider delays.

## Independent timing check

On 2026-12-20 UTC the same binary ran the three-file fixture through a
temporary loopback relay. Each live CLI session used one fresh HTTP/2
connection to DeepSeek. The relay streamed responses as received and timed
connection setup, response headers, first body bytes, first nonempty text
or tool output, and stream end. A concurrent HTTP/2 ping sampled round-trip
time to the edge. For each complete trial the relay then served the same
eight response bodies from memory to a fresh CLI session at the same width,
without upstream calls or simulated waits. This preserves the tool work and
response parsing but changes network pacing and chunk boundaries.

The first six widths were 1, 3, 3, 1, 1, 3. After a pause the order was
reversed to 3, 1, 1, 3, 3, 1. Trial 10 ended with an incomplete answer when
a child declined to read the existing retry.txt file. It made seven requests
and stopped before replay. Its cost is included below, and its incomplete
work is excluded from paired timings. No replacement trial was added.

- The 11 complete live runs took 2.67–8.11 s. Their local replays took
  78–87 ms. The CLI and relay measured each live request within 3 ms of
  one another across 88 requests.
- In the ten requests taking over one second to produce output, headers
  arrived within 365.1 ms. The additional wait from headers to first output
  was 1.33–2.18 s, versus a median of 151 ms for the other 78 requests.
  Edge pings for those ten were 12–25 ms. A ping samples only one point
  during a request and cannot rule out every network delay.
- The largest wait occurred on the opening parent request of serial trial 8,
  before it launched any children. The parent received headers at 358 ms and
  the first tool output at 2,543 ms.
- The diagnostic runs used 338,060 live tokens across 95 requests, with no
  retries. Bonsai estimated $0.007451 for all 12 live runs. Local replays
  incurred no provider charges.

[Timing measurements](parallel-delegation-latency.json) include relative
request starts, elapsed times, and token totals. Header, first body, first
output and stream end times start at upstream request dispatch. Relay elapsed
time also includes connection setup on the first request. The relay changed
the transport, so these runs diagnose latency separately from the original
release comparison.
