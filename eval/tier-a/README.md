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
gets a fresh workspace (a git repo with one commit) and a fresh `BONSAI_HOME`;
the provider key comes from the environment or the repository `.env`
(`<PROVIDER>_API_KEY`). Self-review is forced off unless `--self-review`.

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
