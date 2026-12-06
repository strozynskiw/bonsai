# Release-binary performance baselines

These JSON files are reviewed outputs from the ignored native performance harness in
`tests/performance_baseline.rs`. A baseline is comparable only when its target, runner
class, profile, and Rust toolchain match the current run. Reports contain numeric
aggregates, raw samples, source and binary identities, and no prompts, code, headers,
credentials, environment values, stderr, or absolute workspace paths.

Build the pre-eviction control, then the shipping binary, from a clean checkout:

```sh
cargo rustc --release --locked --bin bonsai -- --cfg bonsai_perf_unbounded_layout_cache
cp target/release/bonsai target/release/bonsai-pre-eviction
cargo build --release --locked
cp target/release/bonsai target/release/bonsai-shipping

BONSAI_PERF_PRE_EVICTION_BINARY=target/release/bonsai-pre-eviction \
BONSAI_PERF_BINARY=target/release/bonsai-shipping \
BONSAI_PERF_REPORT=target/perf/$(rustc -vV | sed -n 's/^host: //p').json \
BONSAI_PERF_SAMPLES=5 \
BONSAI_PERF_LONG_SESSION_SAMPLES=3 \
BONSAI_PERF_RUNNER_CLASS=local-native \
cargo test --release --locked --test performance_baseline -- \
  --ignored --nocapture --test-threads=1
```

Use a stable `BONSAI_PERF_RUNNER_CLASS` label for one comparable hardware/runner class;
it defaults to `local` for ad hoc runs and is part of the fail-closed comparison identity.

To measure an extracted official RC artifact instead of Cargo's freshly built binary,
also set `BONSAI_PERF_BINARY=/absolute/path/to/bonsai`. To compare against a reviewed
reference, set `BONSAI_PERF_BASELINE` to the matching file in this directory.

The harness records fresh-home and returning-home startup to the first parsed visible TUI
frame, idle CPU from the process CPU-time delta across a settled three-second window and
peak RSS during that window, headless spawn-to-first-assistant-output, final
shared-snapshot persistence, exact binary bytes and SHA-256, provider-reported context
growth and cache reuse, and deterministic representative-task token cost. Noisy system
metrics fail only when both their relative and absolute material margins are crossed;
deterministic token, cache, and cost metrics use tighter margins.

Schema 3 records paired long-session samples and uses a responsive VT100
emulator for first-frame timing. Earlier reports included a two-second
keyboard-capability timeout caused by a silent PTY; they are not comparable.
The emulator replies to primary device attributes without claiming enhanced
keyboard support. The real TUI completes one
scripted provider turn, then accepts 2,000 rejected local provider selections.
Eight existing connections receive fixed 768-byte Markdown display labels, making each
rejection list several KiB of available providers from a short command, without
increasing the number of provider-state rows saved by each command. Repeated
short emphasis runs stress cached layout spans; plain paragraphs can hide the
cache signal behind transient snapshot serialization peaks. The report records
this label pattern as part of the workload.
This avoids paste chips, model requests and theme/cache invalidation. The
120×100 viewport fits a complete item, and each item must paint its marker
before the next submission starts, so layouts grow incrementally rather than all
being allocated in a single frame. The driver visits the oldest content and
returns to the tail, then checks the exact persisted item count. Screen capture
is bounded to the current viewport. RSS is sampled while waiting for frames,
and the report keeps the observed peak and final RSS for each fresh process.
The next submission also waits for the current snapshot to commit, so queued
snapshots cannot masquerade as cache retention or race another SQLite writer.
Each process has a thirty-minute watchdog, including a stalled PTY write.
The persistence barrier follows the app’s 500 ms flush interval, so a pair
takes roughly 35 minutes before runner-specific overhead.

The control uses the same source and toolchain with only layout eviction disabled
by an explicit rustc cfg; it is never packaged. Bounded/control execution order
alternates across samples. Both binary identities, workload dimensions and raw
RSS measurements are included. The report records the measured RSS
difference, including a negative saving when the bounded process peaks higher.
Paired measurements are observations, without an assumed universal saving:
transient snapshot allocations and OS memory behavior can dominate the peak.
Reviewed-baseline peak RSS regressions use the existing 20% / 16 MiB noise
margins. Release jobs build the control first
and rebuild the normal binary before measuring and packing the artifact.
An immutable shipping copy prevents Cargo's test build from substituting a
binary with different dev-dependency feature unification for either measurement
or packaging.

The CI workload uses a deterministic loopback provider without credentials;
local live TUI verification uses DeepSeek. The large transcript itself is local
output and does not require thousands of paid model calls.

`BONSAI_PERF_LONG_SESSION_SAMPLES` overrides only the paired workload's sample
count (1–30). A single pair is useful for local fixture diagnostics; release
jobs use three pairs alongside five samples of the shorter scenarios. The
report records both counts. Review multiple pairs before accepting a baseline.

Baseline changes are never accepted automatically. Review the raw samples, runner class,
toolchain change, binary diff, and any violations before replacing a JSON file. A target
without a checked-in baseline records historical-regression evidence until its first
native run is reviewed. Paired measurements are still recorded on every target. The release workflow
measures the exact binary it publishes; RC qualification
then proves the archived binary has the report's SHA-256 and size. Local reruns against a
downloaded binary are diagnostic and do not replace that hosted-runner evidence.

The separately runnable `startup::warm_startup_budget` case records cold and
warm TUI first-frame latency and ACP `session/new` responses over real stdio.
It uses Python 3 for a local stdio MCP fixture with 20 tools. A deliberately two-second cold discovery must leave first-frame and
session creation latency within budget. The cold TUI run then waits for cache
priming before it exits; subsequent TUI and ACP launches must reuse it without another
server spawn, and the report records the spawn counts.
All four p95 values must be at most 500 ms on the pinned native runner. It writes
`<report-stem>.startup.performance.json` with the binary and runner identities
and raw samples (startup report schema 2). The default budget is 500 ms; `BONSAI_PERF_STARTUP_BUDGET_MS`
can name a runner-qualified budget in milliseconds. Shared release hosts set it
to `record` to collect per-target evidence until qualified; a missing setting
still enforces 500 ms, and malformed or zero budgets fail closed. Release CI
runs the startup case alongside the full memory baseline.
For short local profiling (without the long-session workload):

```sh
BONSAI_PERF_BINARY=target/release/bonsai-shipping \
BONSAI_PERF_REPORT=target/perf/local.json \
BONSAI_PERF_STARTUP_BUDGET_MS=500 \
BONSAI_PERF_SAMPLES=5 \
BONSAI_PERF_RUNNER_CLASS=local-native \
cargo test --release --locked --test performance_baseline \
  startup::warm_startup_budget -- --exact --ignored --nocapture
```

Startup stages are logged under `bonsai::startup` (storage, local catalog,
provider session, policy/config, project context, MCP, tools/provider, agent,
session hooks, terminal setup and first frame). Each line gives the stage,
scope-total and process-total milliseconds; it contains no prompt or credentials.
Use `BONSAI_LOG=info` and the session log to find a slow stage before changing
budgets. The TUI first-frame event's `process_ms` includes process initialization;
the ACP `session/new` event's `total_ms` covers that request's session creation.
