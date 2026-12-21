# Eval harness

`bonsai eval` runs source-controlled fixture tasks through the **normal agent
and tool loop**, grades the resulting worktree, and writes a JSON report. It is
the release-gating correctness and efficiency instrument: mock mode is fully
deterministic and needs no credentials, so it runs in CI on every change.

This page is the orientation; [`eval/README.md`](../eval/README.md) is the
authoritative reference for the suite schema, graders, budgets, baselines, and
adapters — keep that file the single source of truth when they disagree.

## Interrupted cross-file recovery

Run `cargo test --locked --test surface_smoke interrupted_fix_resumes_verifies_and_rewinds`
for the shared [rewind](https://github.com/strozynskiw/bonsai/issues/238) and
[recovery comparison](https://github.com/strozynskiw/bonsai/issues/256) case.
The portable sources and grader live in `eval/fixtures/interrupted-fix/`.
The task is to change the producer and consumer to the public `value` field.
Stage the original producer, prepend a local annotation in the worktree, and
leave the consumer untracked. Interrupt after the producer edit and add an
unrelated user file before resuming the same session.

The automated run uses a loopback provider and the real CLI. The independent
grader (`python3 -B verify.py`) fails on the partial fix, passes as a
caller-owned `--verify` check on resume, and fails again after undoing the
resumed turn. A second rewind restores the interrupted turn's original bytes,
index and conversation. Other harnesses can run the same grader in the
fixture workspace when comparing resume and fresh restart.

The [maintainer pilot guide](maintainer-pilot.md) uses this fixture for a
synthetic rehearsal and keeps it separate from participant outcomes.

## Experimental language matrix

Run `cargo run --locked -- eval --suite eval/suites/language_acceptance.toml --qualification --mode mock --out target/qualification`
for the eight language/LSP cells. This executes real native tests and scripted
independent review, but uses fake available LSP servers and makes no paid calls.
The qualification workflow uploads only `qualification.json`; raw databases,
worktrees and private stage evidence must not be published.

Live qualification and baseline freezing remain disabled pending completion of
provenance, promotion and strict comparison. See the [qualification status and
remaining #13 work](../eval/README.md#experimental-qualification-matrix-13).
Deterministic mock success is not a live model release qualification.

## Running

```sh
bonsai eval                                  # default: mock mode, default suite
bonsai eval --mode mock --json               # print report JSON to stdout
bonsai eval --suite eval/suites/m2_10.toml --task t01_readme_agentic
bonsai eval --mode live --provider anthropic --out target/eval-live
```

- **Mock mode** (default) scripts the provider's tool calls from the suite
  file, but everything downstream — batching, read-before-write guards,
  diffs, token accounting, compaction — is the real agent path.
- **Live mode** uses a real provider: `--provider`, then `BONSAI_PROVIDER`,
  then the saved current provider (the same selection order as
  [headless mode](headless.md)). `--model` and `--effort` are live-only
  overrides, recorded in the report.
- `--fail-on-task-failure` makes task, grader, and budget failures exit
  nonzero — use it in CI and release gates. Harness, suite, CLI, fixture, or
  auth/config errors always exit nonzero regardless.
- `--seed <u64>` overrides the suite seed for the run.
- `--record-provider-streams <dir>` (live mode) captures the provider streams a
  run consumed; `--mode replay --replay-dir <dir>` replays them keylessly with
  the same suite, seed and build. Replay checks the agent, not HTTP/SSE
  parsing. See [provider stream capture](../eval/README.md#provider-stream-capture-and-keyless-replay).
- `bonsai eval adapter run --request <path>` and
  `bonsai eval adapter import-harbor --result <path> --out <path>` drive and
  import external benchmark runs ([adapters](../eval/README.md)).
- `--baseline <path>` compares the run against a versioned baseline profile
  (exact suite/provider/model/effort identity) and fails below the
  correctness floor or above any configured efficiency tolerance.

Each run writes `target/eval/<run-id>/report.json` plus a CI-friendly
`summary.md`, and keeps an isolated `storage/bonsai.db` for forensics —
`eval/README.md` includes ready-made SQL for cache and read-efficiency
regressions.

## Suites

Suites are TOML files: an `id`, a `seed`, optional suite-wide `repetitions`, and
`[[tasks]]` entries with a fixture directory, a prompt, an optional mock script,
and graders. Beyond the simple
read/write shorthand, tasks can exercise release scenarios: raw tool-call
batches with malformed arguments, deterministic cancellation and resumption,
truncated provider responses, forced compaction with a mock context window,
prompt-cache simulation with forbidden request substrings, and
shared-workspace tasks that run a second real agent session against the same
worktree to verify the workspace lock and change attribution. Queued human
follow-ups exercise additive, superseding, and status-request steering through
the same in-flight queue as the TUI.

Five grader types verify outcomes:

| Grader | Checks |
| --- | --- |
| `test-pass` | A trusted command exits 0 in the copied worktree within `timeout_secs` |
| `file-state` | A relative path's existence/absence, required/forbidden text, or exact equality with an expected file |
| `assertion` | Required/forbidden text in the final assistant output |
| `changed-files` | Exact, required, or forbidden paths observed changing during the agent run |
| `tool-effects` | Required or forbidden successful tool-effect classes |

Suite-level `[budgets]` (overridable per task) bound logical turns, provider
attempts, duration, prompt/completion/uncached tokens, cost, per-turn
completion size, missing usage rows, re-reads of unchanged paths, and
post-warmup cache percentage.

## Release and efficiency suites

- `eval/suites/release_gating.toml` — transport, cancellation, batching,
  permissions, compaction, and shared-workspace safety.
- `eval/suites/language_acceptance.toml` — dependency-free Rust, TypeScript,
  Python, and Go repositories whose initial implementations fail their native
  tests; the agent must inspect, fix, and pass a clean re-run.
- `eval/suites/intent_continuity.toml` — deterministic queued-steering,
  pressure-compaction, and episode-recall continuity checks.
- `eval/suites/intent_authority.toml` — repeated live-model checks across full
  and SMOL explanation, review, verification, monitoring, implementation, and
  established-pattern engineering tasks. Run it on two model families for a
  release qualification.
- `eval/suites/task_todo.toml` and `eval/suites/read_efficiency.toml` — the
  end-to-end efficiency benchmarks. Run both on Codex and at least one
  non-Codex transport before changing read reuse, cache shaping, retry, or
  batching behavior.

## Versioned baselines

Baseline files (`eval/baselines/*.toml`, `schema_version = 1`) pin a
suite/provider/model/effort profile with a `score_percent` correctness floor
and optional efficiency tolerances (token growth, cost growth, duration
growth, cache-reuse drop, repair-turn increase). Omitted tolerances stay
diagnostic; configured gates fail closed when a measurement is missing.

## External benchmark adapters

`bonsai eval adapter run` executes the normal structured headless surface
inside a workspace prepared by an external harness (SWE-bench, Harbor,
Terminal-Bench 2), with every policy and budget explicit in a versioned JSON
request. Adapters never install harnesses or download datasets, and benchmark
content enters bonsai as untrusted data, not instructions. Pinned upstream
commits and the result schemas live in
[`eval/README.md`](../eval/README.md#external-benchmark-adapters).

## Adding a task

1. Add or reuse a fixture directory under `eval/suites/fixtures/`.
2. Add a `[[tasks]]` entry with a unique id and prompt.
3. Add a mock script that reads existing files before writing them
   (the read-before-write guard is live in mock mode too).
4. Add graders that verify observable worktree state and final output.
5. Run `cargo run --locked -- eval --mode mock --task <id> --json`.
