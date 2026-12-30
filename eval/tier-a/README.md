# Tier A: local harness-quality suite

A small, frozen, polyglot set of coding tasks that runs `bonsai -p` against real
models and grades the result with hidden checks. It exists to compare **harness
changes** (two bonsai binaries, `--bonsai`) on the same model, not to rank
models. See issue #265.

It needs no Docker: Rust, Python 3.11+, Node 24+ and Go must be on `PATH`.

## Commands

```sh
# Offline: every reference solution passes, every starting repo fails.
python3 -I eval/tier-a/run.py preflight

# Paid: run tasks against a model. Results append to a new JSONL file.
python3 -I eval/tier-a/run.py run --provider deepseek --model deepseek/deepseek-flash \
  --label baseline --reps 1 --out target/tier-a/baseline-flash.jsonl

# Summaries and paired comparison.
python3 -I eval/tier-a/run.py report target/tier-a/baseline-flash.jsonl
python3 -I eval/tier-a/run.py compare target/tier-a/baseline-flash.jsonl target/tier-a/candidate-flash.jsonl
```

`run` uses `target/release/bonsai` unless `--bonsai` is given. Each attempt
gets a fresh workspace (a git repo with one commit) and a fresh `BONSAI_HOME`.
API providers use `<PROVIDER>_API_KEY` from the environment or the repository
`.env`. Self-review is forced off unless `--self-review`.

See [the GPT Terra results](../evidence/terra.md) for all 43 tasks, the
paired checks and the delegation attempts. The
[code mode experiment](../evidence/code-mode.md) compares the same tasks
and three MCP workloads.

## Codex plan runs

These live runs consume plan quota. Confirm that the selected model is
included and agree on a limit before running. Keep them out of release CI.
The offline tests use only synthetic data.

```sh
python3 -I eval/tier-a/test_run.py
python3 -I eval/tier-a/test_delegation.py
```

Supply a local executable as `$LAUNCHER` that runs the pinned Bonsai binary
with its arguments unchanged. Give it a dedicated, temporary profile
authorized via `/authorize codex`. For each trial it must initialize the
runner's fresh `BONSAI_HOME` with that login reference and any required model
metadata, preserving existing files. Leave `HOME` isolated, keep credentials
out of tool subprocesses, and disable API-key fallback. Use an isolated
outer `HOME` for the hidden graders too. Record the underlying binary hash
separately because the runner hashes the launcher.

```sh
python3 -I eval/tier-a/run.py run --provider codex --model openai/gpt-6.1-terra \
  --effort high --jobs 2 --reps 1 --bonsai "$LAUNCHER" \
  --label terra --out target/tier-a/terra.jsonl
```

A pass requires a completed process, a passing grade, allowed changes and
the requested answer. The Codex path also checks the returned provider and
model against the selected pair. It uses balanced autonomy and does not
load API keys or inherit
`CODEX_HOME` from the runner. A missing price appears as `null` in JSON
and `-` in summaries. Report plan charges separately from estimated costs.

For the effort comparison, run the same command with distinct output paths
and labels on the two builds, adding the following arguments to both.
The builds should differ only in whether clean verification keeps the
selected effort. Use the same model, effort, limits and tasks.

```sh
--verify-after-edit 'python3 -m unittest' \
--task py-cache-stale --task py-csv-export --task py-date-boundary \
--task py-debug-order --task py-filter-pagination --task py-refactor-split
```

To compare the checks that Bonsai runs on its own after an edit, use
`--after-edit off` and `--after-edit quick` on the same build. Bonsai detects
the commands, and `own_checks` in the results counts them.

Each of these tasks has visible tests. Hidden graders still run after the
agent exits. Check `parent_efforts` in the results before attributing a
difference to effort. A test already run on the final files may skip the
extra verification turn. Keep failed attempts in both arms.

### Three-scope delegation

```sh
python3 -I eval/tier-a/delegation.py --model openai/gpt-6.1-terra --effort high \
  --bonsai "$LAUNCHER" --out target/tier-a/delegation.json
```

The runner takes the files, prompt and budgets from the
[original comparison](../evidence/parallel-delegation-deepseek-flash.json).
It alternates widths 1, 3, 3, 1, 1, 3 and saves every attempt. Each session
uses a private database initialized with `--prompt-budget`. The launcher
must preserve it for the timed call. Timing uses the recorded completion
time and attempt latency of each request. The summary includes only
complete pairs with correct ordered answers, eight reported requests,
no retries or parent rereads, and observed concurrency matching the
requested widths. If a cost cap is set and pricing is unknown, Bonsai runs
the children serially. Keep the cap and report that fallback.

## Task layout

```
tasks/<id>/
  task.toml     metadata and the prompt
  repo/         starting workspace (committed before the run)
  dirty/        optional: files written after the commit, left uncommitted
  hidden/       copied over the workspace after the run, before grading
  solution/     overlay on repo/ that makes the task pass (preflight only)
  grade.sh      run with `sh grade.sh` in the workspace; exit 0 = pass
```

`task.toml`:

```toml
id = "rs-ring-buffer"          # must equal the directory name
language = "rust"              # rust | python | typescript | go | shell
category = "bugfix"            # bugfix | feature | refactor | debug | behavior
prompt = """What the user types. Never mentions hidden tests."""
allowed = ["src/**"]           # globs the agent may change (README/docs always allowed); others = scope fail
timeout_seconds = 300          # optional, default 300
forbid_changes = false         # optional: true = any workspace change fails
answer_regex = ""              # optional: final answer must match (Python re, case-insensitive)
initial = "fail"               # optional: expected grade of repo/ (+dirty/) without solution
```

Rules for authors:

- The grade must be **deterministic, offline and fast** (< 60 s). No network,
  no dependency downloads: Rust tasks use only `std`, Python only the stdlib
  (`unittest`), TypeScript runs with plain `node` (type stripping, no
  `tsc`/npm), Go only the standard library.
- Hidden checks test behavior the prompt states. Don't grade on details the
  prompt leaves open.
- A task must be solvable from the prompt and repo alone, by a strong model,
  in a few minutes.
- `grade.sh` also enforces behavior guards that are not file scope (e.g. a
  dirty file must still have its uncommitted content).
