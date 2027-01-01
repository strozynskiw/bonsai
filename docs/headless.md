# Headless mode

`bonsai -p "<prompt>"` runs one non-interactive coding-agent turn and exits.
The TUI and headless adapters share the same permission engine, run/session
budgets, snapshot writer, cancellation token, recovery workspace, provider
failure guidance, and completion-report classifier — the differences are
explicit and listed [below](#what-headless-does-differently).

```sh
bonsai -p "summarize the repo"
bonsai --print "run cargo test and report failures" --output-format text
bonsai -p "inspect src/main.rs" --output-format json
bonsai -p "run the smoke check" --output-format stream-json
echo "summarize stdin" | bonsai -p
bonsai -c -p "continue the latest session"
```

## CLI reference

The default `ask` level keeps saved allow rules in effect. Edits and commands
that still need approval are denied because a headless run cannot ask you.
Bonsai prints a reminder to stderr before the first model call, except in
silent `--report brief` mode. For routine edits and tests in a trusted project,
use `--autonomy balanced`. Higher-risk actions can still need approval.
Web pages need `auto-accept` or a saved rule for the domain, and so do extension
tools that are not declared read-only. No level lets a command
leave the sandbox, or opens a network that the sandbox blocks. If a request is refused for lack of an approver, Bonsai
skips identical retries but can still try a permitted alternative. The refusal
names the level that would allow it, if there is one.

Flags (both `--flag value` and `--flag=value` forms):

| Flag | Meaning |
| --- | --- |
| `-p`, `--print ["<text>" \| -]` | headless mode; `-`/no text/stdin-pipe reads the prompt from stdin; `--print=<text>` for prompts starting with `-` |
| `-c`, `--continue [id]` | resume the latest (or a specific) session |
| `--output-format text\|json\|stream-json` | default `text` |
| `--output-schema <file>` | the final answer is [JSON that matches this schema](#answers-in-a-fixed-shape); conflicts with `--report brief` and `--summary-max-chars` |
| `--model <id>`, `--effort <level>` | one-run model/effort override, saved defaults untouched |
| `--mode full\|smol\|tiny\|pure` | one-run [work mode](context.md#work-modes): how much prompt and how many tools go out with each request |
| `--autonomy <level>` / `--yolo` | raise autonomy (default `ask`; `BONSAI_AUTONOMY` also works) |
| `--max-turns <n>` | cap agent tool-call iterations |
| `--unlimited-turns` | disable the per-run iteration ceiling; conflicts with `--max-turns` |
| `--max-generation-seconds <s>` | cap each provider attempt (overrides `BONSAI_MAX_GENERATION_SECONDS`) |
| `--max-output-chars <n>` | cap streamed reasoning+output per attempt (overrides `BONSAI_MAX_STREAMED_CHARS`) |
| `--max-tool-seconds <s>` | cap each tool execution; a stalled call is cancelled without killing the run |
| `--wait-for-limit <s>` | when a plan's usage limit resets within this time, wait for it and continue once. Without it the run ends with `provider_rate_limit` and `resets_at`. `--timeout` still applies |
| `--prompt-budget` | print the static first-request token breakdown (persona, project context, each tool schema) as JSON and exit; reads no prompt and makes no model call |
| `--add-dir <folder>` | open a [folder outside the project](tools.md#folders-outside-the-project) for reading; repeatable |
| `--append-system-prompt <text>` | trusted operator instructions appended before generated project context |
| `--timeout <s>` | cancel the whole run with exit 124 |
| `--unlimited-time` | disable the saved per-run wall-clock ceiling for this invocation; conflicts with `--timeout`. Explicit session budgets, per-call limits and cancellation remain active |
| `--isolation auto\|worktree\|off` | Git [recovery boundary](recovery.md); `auto` (default) isolates mutating runs at `balanced`+ |
| `--report full\|brief` | `brief`: stdout is a single [brief object](#managed-subagent-mode); conflicts with `--output-format` |
| `--verify <cmd>` | caller-owned check run after the agent finishes (repeatable) |
| `--verify-retries <n>` | send failing checks back to the agent up to `n` times (default `0`) |
| `--scope <glob>` | hard write allow-list, relative to the project (repeatable) |
| `--summary-max-chars <n>` | cap the templated summary (`brief` default 1200) |
| `--blocker-exit` | stop with exit `4` and fill `blocker` instead of guessing |

Other subcommands share the binary: `bonsai eval` ([Eval](eval.md)),
`bonsai recovery …` ([Recovery](recovery.md)), `bonsai doctor [--json]
[--online]` ([Troubleshooting](troubleshooting.md)),
`bonsai completions bash|zsh|fish`, and `bonsai model-catalog check <path>`.
Interactive-only flags: `--reduced-motion`, `--screen-reader`.

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | completed successfully |
| `1` | agent/provider/tool/runtime failure, or a `budget_exhausted` result |
| `2` | CLI usage error, or a [slash command](#slash-commands) that cannot run here |
| `3` | auth/config error |
| `4` | blocked on a caller decision (`--blocker-exit`) |
| `124` | `--timeout` |
| `130` / `143` | interrupted by Ctrl+C / SIGTERM |

## Provider selection

`BONSAI_PROVIDER` selects the provider for a new run; unset, bonsai uses the
persisted current provider, then falls back to `opencode`. When `opencode` is
not connected and exactly one other provider is, bonsai uses that one, in the
terminal too. On `-c` resume
the session pins its stored provider/model/reasoning and ignores
`BONSAI_PROVIDER` (`--model` still overrides). Per-provider env vars
(keys/models/base URLs — full list in
[Providers](providers.md#built-in-connections)) override saved settings;
web-search env vars are read at startup too.

## Output formats

On Unix, closing the last reader of a stdout pipe cancels the active run,
even while Bonsai is buffering an answer. This also applies to JSON output
and `--report brief`. If a downstream program such as `head` may exit early
and you want the run to finish, redirect stdout to a file and read that file.

Every JSON object and stream event carries `schema_version: 1`; the
[compatibility contract](compatibility.md) governs changes. Human-readable
text and TUI layout are *not* machine-readable surfaces.

**`text`** streams the assistant’s answer to **stdout**. Progress, tool
activity, errors, the compact completion report and
`Resume: bonsai -c <id>` go to **stderr**.

In `text` and `json`, reasoning fragments on stderr join up into lines.
Each nonempty line starts with `[reasoning]`. Use `--report brief` for a
quiet JSON summary or `--output-format stream-json` for the individual
`reasoning_delta` events.

A finished run's status output ends with one line naming the runtime breakdown
— the clock the budget charged, critical path, active compute, waiting, and a
row per recorded category and lane — for example
`timing (active compute): critical path 611000ms, active compute 302000ms,
waiting 308000ms | model parent 251000ms, user wait parent 303000ms`. In
`stream-json` the same text arrives as a `status` event. See
[Runtime timing](timing.md).

**`json`** — one final object on stdout:

```json
{
  "schema_version": 1,
  "status": "completed | failed | budget_exhausted | interrupted | …",
  "output": "…",
  "provider": "anthropic", "model": "…", "session_id": 42,
  "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0,
             "cost_micros": 0, "input_cache": { "read_tokens": 0, "creation_tokens": 0,
             "total_input_tokens": 0, "hit_rate_percent": 0 } },
  "persistence_duration_ms": 0,
  "budget_exhaustion": { "kind": "run_time", "limit_seconds": 300 },
  "verification": { "…": "…" },
  "completion_report": { "…": "…" }
}
```

An unpriced model reports `cost_micros: null`. A known zero price is
`0`. The v1 field `input_cache.hit_rate_percent` is in tenths of a percent,
so `681` means 68.1%. Divide the total cache reads by the total input tokens
when combining several runs.

`budget_exhaustion` appears only on `status: "budget_exhausted"` and is a
typed object (`kind` ∈ `max_turns`, `session_turns`, `session_time`,
`run_time`, `generation_time`, `provider_output`, `session_output`,
`session_cost`, `provider_generation`, `provider_rate_limit`,
`provider_quota`, with limit/used fields per kind). `provider_rate_limit` also
has `resets_at` in Unix seconds when the provider said when the limit resets.

**`stream-json`** — newline-delimited events, each versioned, each with a
`type`:

| Event | Payload |
| --- | --- |
| `assistant_delta`, `reasoning_delta` | `{text}` |
| `status` | `{text}` (progress/thinking) |
| `error` | `{text}` |
| `attempt_discarded` | marker: a failed attempt's streamed output was retracted |
| `tool_started` | `{id, name, arguments}` |
| `tool_output` | `{id, output}` |
| `tool_finished` | `{id, result, status, diff?}` |
| `context` | `{used_tokens, budget_tokens, last/session prompt+completion tokens, session_cost_micros, last_turn_cost_micros}` |
| `final` | the full `json`-mode object, flattened |

Consumers must tolerate new optional fields, enum values, and event types
within schema 1.

## Answers in a fixed shape

`--output-schema <file>` takes a [JSON Schema](https://json-schema.org) and
makes the final answer a JSON value that matches it, so a script does not have
to parse prose:

```sh
bonsai -p "List the public functions in src/lib.rs" \
  --output-schema functions.schema.json > functions.json
```

Bonsai checks the answer itself, so this works with every provider. An answer
that does not match goes back to the model with the exact errors, at most two
times. A run that never matches ends as `failed` with exit `1`, and the errors
are in `task_terminal_reason`.

- `text` prints only the JSON to stdout, and nothing when no answer matches.
- `json` and the `final` event of `stream-json` carry the value in
  `structured_output`. The field is absent when no answer matches.

Bonsai reads the schema before the first model call and exits with `2` when it
cannot check every rule in it. It supports `type`, `enum`, `const`,
`properties`, `patternProperties`, `additionalProperties`, `propertyNames`,
`required`, `items`, `prefixItems`, `contains`, `uniqueItems`, `allOf`,
`anyOf`, `oneOf`, `not`, the `min…`/`max…` limits, `multipleOf`, `pattern`,
and `$ref` inside the file. `format` is a hint for the model and is not
checked.

## Managed subagent mode

When another agent delegates work to bonsai, it usually wants a small, fixed
answer rather than a transcript it has to read. The managed options give it
one:

```sh
bonsai -p "delete the import code" --yolo --report brief \
  --scope 'src/import/**' --scope Cargo.toml \
  --verify "cargo check -p nuscore" --verify-retries 2 \
  --blocker-exit
```

`--report brief` writes exactly one JSON line to stdout. Everything else —
transcript, tool output, completion report — stays in the session store, and
nothing goes to stderr unless the run failed fatally:

```json
{"schema_version":1,"status":"succeeded","exit_code":0,
 "session_id":510,"recovery_id":"…","worktree":"/path","base_commit":"abc123",
 "changed_files":[{"path":"src/import/mod.rs","added":0,"removed":340,"kind":"deleted"}],
 "verification":[{"cmd":"cargo check -p nuscore","exit":0}],
 "summary":"Done: …\nNot done: …\nDeviations from brief: …\nOpen questions: …",
 "blocker":null,"cost_micros":1234}
```

- `status` is `succeeded`, `failed`, `blocked`, or `budget_exhausted`.
  `scope_violations` is added when files changed outside `--scope`.
- `changed_files` comes from the recovery point (baseline → result) for an
  isolated run, or from the working tree against `HEAD` otherwise.
- `verification` lists each `--verify` command with its exit code; `tail`
  (the last 20 lines, redacted) appears only for a failing one. Commands run
  with `sh -c` in the run's worktree, each capped by `--max-tool-seconds`
  (default 15 minutes). When a check fails and retries remain, the agent gets
  the failing tails as a follow-up prompt in the same task.
- `--scope` rejects `write`/`edit`/`apply_patch` calls outside the allow-list
  before authorization, even under `--yolo`. Shell commands cannot be
  intercepted that way, so after every attempt the working tree is checked
  too; an out-of-scope change is sent back like a failing check and fails the
  run if it survives.
- `summary` is the last `Done:` / `Not done:` / `Deviations from brief:` /
  `Open questions:` template the agent wrote (the system prompt asks for it),
  capped at `--summary-max-chars`.
- With `--blocker-exit`, a final line `BLOCKER: <question>` ends the run with
  exit `4`, `status: "blocked"`, and the question in `blocker`; checks are
  skipped. Answer with `bonsai -c <session_id> -p "<answer>"` using the same
  flags: a resumed isolated run reopens its own recovery worktree, so it
  continues on top of the earlier changes.

Run `bonsai help print` or `bonsai -p --help` for the options, brief report
fields and exit codes.

Several managed runs can work at once: each has its own worktree, session,
and scope. Give them non-overlapping `--scope` values and land them one
after another with `bonsai recovery merge`; a later merge applies three-way
on top of the earlier ones and refuses only on a real conflict.

Review risky files without dumping the whole change with
`bonsai recovery diff <recovery_id> --stat` or `--path <file>`.

In `json`/`stream-json` output the same verdict appears as an optional
`managed` object on the final payload whenever a managed option is used.

## The completion report

Derived from bonsai's ledgers, not the model's recollection: structured
`changed_files` (path, status, intent, ±lines), verification evidence,
self-review disposition, authorization counts (allowed / denied /
user-approved / policy bypasses), token/cost usage with session-budget
state, and `caveats` — appended for unresolved tool failures, missing or
failed verification after file changes, unfixed review findings, denied
authorizations, or an unenforceable cost budget. A nominally-complete run
with an unresolved tool failure is reclassified as `failed`.

`verification_evidence` is the machine-readable delivery view. Its
`freshness` is `fresh`, `stale`, `skipped`, or `blocked`; `workspace_binding`
is a short identifier for diagnosis, and `reason` carries a typed reason when
no fresh pass exists. Freshness is computed by comparing every check's
pre-execution workspace binding with a new binding captured immediately before
the completion report is built. Consumers must not treat a persisted `passed`
status, or claims in assistant output, as fresh evidence when these bindings
do not match.

## Slash commands

`bonsai -p "/doctor"` runs a built-in command, prints the result and exits. It
starts no session and no agent run. The Headless column in
[Slash commands](slash-commands.md) lists what works.

```sh
bonsai -p /ctx                     # what a new run would put in the context
bonsai -c -p /cost                 # usage of the latest session
bonsai -c 52 -p /compact           # shorten session 52 and save it
bonsai -p "/remember use tabs" --output-format json
```

- `/ctx`, `/perf`, `/cost` and `/compact` accept `-c`; other commands refuse it.
  `/compact` asks the model for a summary unless you add `deterministic`.
- `/test` and `/build` are agent runs, and so are your
  [custom commands](slash-commands.md#custom-commands).
- With `json` and `stream-json`, stdout is one object, also after a failure:
  `{"type": "command_completed", "schema_version": 1, "status": "completed | failed", "command": "/ctx", "output": "…"}`,
  plus `session_id` with `-c`.
- The exit code is `0` on success, `1` when the command failed, and `2` when it
  did not run: a mistyped name, or a command that needs a running session.
- Only the prompt argument is checked for built-in commands. Piped text is
  sent as a prompt. So is an argument that starts with a path, such as
  `/etc/hosts`.

## What headless does differently

The surface contract is explicit (`src/runtime.rs`):

| Axis | TUI | Headless |
| --- | --- | --- |
| Prompts | interactive | **denied immediately** — permission asks fail with guidance toward `--autonomy`/rules; the `question` tool fails instead of blocking; sandbox escapes are always denied |
| Repository map | built in the background | built eagerly before the run |
| Background subagent wake | parking + wake loop | disabled — an unresolved wait state is an error |
| Volatile context | refreshed each turn | frozen for the one-shot run |
| Sandbox preferences | persisted interactive choices restored | read from config/env only |
| Session binding | created after startup | **session id exists before runtime assembly** |
| Workspace trust | can prompt | keeps restricted posture until an interactive session trusted the workspace |
| Custom commands | `/<name>` from the composer | a prompt starting with `/<name>` is expanded from the [custom command](slash-commands.md#custom-commands) before the run; project commands need a trusted workspace |

## Recovery and CI

Mutating headless runs execute in a detached [recovery
worktree](recovery.md) by default (autonomy `balanced`+); the source
checkout is untouched during the run and a recovery id prints at the end.
An automatic mutating run outside Git refuses to start unless
`--isolation off` opts out.

CI example:

```sh
BONSAI_PROVIDER=anthropic ANTHROPIC_API_KEY="$ANTHROPIC_API_KEY" BONSAI_AUTONOMY=balanced \
  bonsai -p "run the test suite and summarize the result" \
  --max-turns 20 --max-generation-seconds 300 --max-output-chars 120000 \
  --max-tool-seconds 300 --timeout 900 --output-format json
```

`bonsai -p /test` and `bonsai -p /build` expand to the bounded
[verification workflows](configuration.md#verification); stale, failed,
interrupted, or incomplete verification exits non-zero.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| CLI parser | `src/cli/` |
| Headless driver | `src/headless/mod.rs` |
| Output sink & schemas | `src/headless/sink.rs` |
| Surface capability contract | `src/runtime.rs` |
| Completion report | `src/completion_report/` |
