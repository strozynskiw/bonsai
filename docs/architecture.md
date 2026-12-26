# Architecture

The Rust agent lives in a binary crate (edition 2024, Tokio, ratatui).
The CLI runs it as `bonsai`. The separate Tauri app under `desktop/`
ships a private copy named `bonsai-agent`. Each open folder gets its own
local server. The app and its agent exchange the [workspace trust
decision](desktop.md#workspace-trust) through private pipes before project
configuration loads. See [Distribution](distribution.md) for package layout.

## Module map

```
src/
  main.rs               thin entry; parses CLI, dispatches mode
  cli/                  hand-rolled arg parser (Serve / Acp / Run / Print / eval / recovery / doctor / completions)
  bootstrap.rs          TUI startup and runtime wiring
  tool/registry_assembly.rs  per-profile tool construction shared by runtime and eval
  runtime.rs            RuntimeBuilder — surface-neutral assembly + the TUI/headless capability contract
  agent/                turn coordinator, batching, retry, compaction, episodes, guards, self-review
  tool/                 one file per tool; Tool trait, registries, risk classifier, action plans
  provider/             Provider trait, three wire transports, SSE driver, errors, token counting
  model_catalog/        connections + model TOMLs, models.dev merge, live discovery
  model_resolution/     model identity, provider selection and reasoning policy
  session/              provider/session state, credential stores
  storage/              SQLite (sqlx), migrations, snapshots, peers, leases, usage
  storage/artifacts.rs  private file staging, publication and row lookup
  commands/             slash-command grammar, typed actions and shared handlers
  tui/                  event loop (run/), reducer (app/), views, widgets, keymap, themes
  headless/             bonsai -p driver + versioned output sink
  server/               bonsai serve: loopback HTTP + SSE, scoped tokens, admission, artifacts, wire contract
  acp/                  bonsai acp: Agent Client Protocol v1 over stdio, projected from the server controller
  protocol/             surface-neutral session/tool protocol types shared by the surfaces
  eval/                 deterministic eval runner, graders, mock provider, adapters
  hooks/ mcp/ extension/ resource/   extensibility: hooks, MCP, gates, file-based resources
  lsp/ symbol/          language servers; tree-sitter extractors
  memory/               persistent memory stores + hybrid retrieval
  sandbox/              Seatbelt/Bubblewrap/Landlock confinement
  context.rs episode.rs peer.rs recovery.rs redact.rs goal.rs
  permissions.rs approval_review.rs judge.rs interaction.rs run_budget.rs workspace_trust.rs
  self_review.rs completion_report.rs verification.rs
```

Support directories: `models/` (builtin catalog), `migrations/` (SQLx),
`skills/builtin/`, `eval/` (suites/baselines), `e2e/` (tmux TUI smoke
tests), `scripts/` (release tooling), `site/`.

## Startup

`main.rs` loads `.env`, parses the CLI, and builds a tokio runtime per mode.
The TUI path (`bootstrap.rs`): open storage (serialize startup across processes,
take a unique pre-upgrade backup, and run migrations atomically) → resolve the
project → load the **workspace trust**
gate *before* any project-owned config → load the model catalog (project
layer only if trusted; background models.dev refresh) → build the provider
registry from the catalog → load session state → build the interaction
channel → `RuntimeBuilder::build`.

SQLite startup holds a persistent owner-only file lock while taking the backup
and committing the migration transaction. A failed upgrade rolls back all pending
migrations without replacing the live database or its WAL files; the backup stays
available for recovery. This preserves writes from clients already using the store.

`RuntimeBuilder` (`runtime.rs`) is the surface-neutral assembly used by both
TUI and headless. It wires, in order: permissions, config (project layer
trust-gated), sandbox, task/terminal/subagent registries, the authorization
ledger, skills + custom agents + memory, project context (repo map eager for
headless), the peer bus, MCP discovery, the hook engine, the episode store,
the four **tool registries**, the provider + prompt estimator, and finally
the `Agent`. The intentional TUI/headless differences are a frozen
capability table on the surface kind — prompts, repo-map timing, subagent
wake, volatile-context refresh, sandbox preference source, and session
binding — so parity is a checked contract, not a convention (see
[Headless mode](headless.md#what-headless-does-differently)).

## The agent loop

One run = one `TurnCoordinator` driving up to `max_iterations` turns
(default 375, budget-overridable):

1. **Preflight** — refresh volatile project state, drain queued user
   messages, then `prepare_context_for_model`: episode evictions, continuous
   GC, token estimation, and compaction when thresholds fire
   ([Context management](context.md)).
2. **Model call** — `chat_stream_with_retry`: up to 3 retries with
   `retry-after`-aware backoff, per-attempt generation-time and
   streamed-char meters, visible retraction of a failed attempt's output,
   then `call_model` records failed usage and activates a provider fallback at
   the request boundary, rerunning preflight with the backup's limits
   ([Providers](providers.md#errors-retries-and-failover)).
3. **Tool execution** — calls are classified
   (`ReadPath`/`WritePath`/`GlobalWrite`/`ParallelBash`/`Independent`),
   packed into conflict-free batches (path-prefix overlap detection), and
   each batch runs under `join_all` with cancellation, per-tool timeouts,
   Pre/PostToolUse hooks, and post-batch context updates
   ([Tools](tools.md#concepts)).
4. **Completion** — a no-tool response first offers the turn to
   [self-review](agents.md#self-review) and after-edit
   [verification](configuration.md#verification); only when both decline is
   the run complete. A completion report is assembled from ledgers
   ([Headless](headless.md#the-completion-report)).

Turn-level guards watch for pathological patterns — repeated identical
inspections, read storms, repeated failed calls, empty responses,
implementation stalls, planning rumination — each with escalating nudges
and, where warranted, a hard stop.

## Key abstractions

- **`Tool` trait** (`src/tool/mod.rs`) — name, description, JSON schema,
  a mandatory `ToolEffectPolicy`, a `ParallelPolicy`, and `execute`.
  Registries are byte-stable in wire order to keep the prompt prefix
  cacheable.
- **`ToolOutput`** — typed results (`Text`, `Read` + evidence, `Edit` +
  diff, `Command`, `Image`, …) plus the two context forms: `TrustedContext`
  (skills only; may become a system message) and `UntrustedContext` (framed
  external data; never promoted). All text is redacted at one choke point.
- **`Provider` trait** (`src/provider/mod.rs`) — implement
  `chat_stream_with_context` for one attempt. The simpler entry points
  supply defaults for options and replay context. Counting and recording
  wrappers forward the context and cancellation token once per attempt.
  The three wire transports share the SSE driver.
- **`SharedSink` / `OutputSink`** (`src/output.rs`) — how the agent reports
  progress without knowing about ratatui: `assistant_delta`,
  `tool_started/finished`, `attempt_started/discarded`, `status`, `context`.
  The TUI forwards events into its reducer; headless writes stdout/stderr or
  JSON events; tests use a stdout sink.
- **`InteractionService`** (`src/interaction.rs`) — the prompt channel
  (permission, sandbox escalation, web domain, MCP tool, hook trust,
  question) with oneshot responders; the noninteractive variant fails
  immediately, which is what makes headless denial uniform.
- **Action plans + risk tiers** (`src/tool/action_policy.rs`,
  `src/tool/risk.rs`) — every effect is typed, tiered, and passed through
  one verdict combiner; every decision lands in the authorization ledger.
  When a request would prompt, the ledger may first ask the optional
  [approval reviewer](autonomy-and-permissions.md#approval-reviewer)
  (`src/approval_review.rs`). Each gate decides in code what it may see.
- **`ReadTracker` / `ReadEvidence`** — digested, coverage-aware read records
  that gate writes, drive stale-read advisories, and let GC collapse
  superseded reads.
- **Two-part project context** — a byte-stable cacheable prefix and a
  `## Volatile state` tail, so prompt caches survive across turns
  ([Context](context.md#how-context-is-assembled)).

## Commands and model selection

The [command registry](../src/commands/registry.rs) owns names, aliases and
argument grammar. It returns typed actions for submission, idle dispatch,
cached reads and immediate actions. The TUI owns the handlers that need
widgets or a running task. A confirmation resumes the resolved submission
so a custom command keeps its expanded prompt.

[Model resolution](../src/model_resolution/selection.rs) looks up identities
and binds them to a working copy. Callers supply environment overrides and
check authorization. For an explicit TUI switch, the picker, typed command
and shortcut use the same [commit path](../src/tui/task.rs). It holds the
session lock while saving preferences and the active session selection
in one SQLite transaction. Only then does it take the agent lock to install
the prepared provider. The commit task publishes the result to the matching
session even if the command waiter was canceled. A failed save leaves the
current session and agent unchanged. A retry shortcut takes precedence over
the persona default for that run.

An [ACP prompt](../src/acp/turn.rs) holds the session’s operation lock
through the last projected event. A competing prompt, a model switch or
idle eviction cannot replace the runtime or consume that turn’s updates.
Cancellation remains available. When loading a session from storage, ACP
restores its saved model and reasoning if the authorized model list for
that workspace still offers the target. Otherwise it uses the startup
selection.

## Persistence and concurrency

SQLite (WAL) holds sessions, context, transcripts, tool calls, usage,
permissions, episodes, and peer state; snapshot groups are
signature-diffed and flushed off the render thread. Concurrent sessions in
one repository coexist through heartbeats, a fenced project-wide write
lease, per-session change attribution, and the peer message bus
([Sessions](sessions.md)). Mutating runs can be isolated in managed
[recovery worktrees](recovery.md).

A context update shares an immutable revision of the session’s usage ledger
with the TUI. A background flush prefers the live agent when available.
If the agent is busy, the writer can use the matching session’s published
revision while preserving newer child usage.

The server scopes a completion artifact to the saved session’s project path.
[Storage](../src/storage/artifacts.rs) owns the private file and database row.
It removes a staged file on a failed insert. If a commit returns an error,
it first verifies that the row is absent before removing the file.

## Design rules that shape the code

From `AGENTS.md`, enforced in review:

- No `lib.rs`; tokio is the only async runtime; tools never print — they
  return `ToolOutput` and the sink decides rendering.
- No per-provider SSE parsers; reuse `provider/sse.rs`.
- Untrusted content must use `ToolOutput::untrusted_context` — never a
  parallel framing path.
- Errors keep their detail (the malformed-tool-arguments path returns the
  tool name, required fields, bad payload, and parse error to the model).
- Tests live inline in `#[cfg(test)]` modules next to the code; the batching
  and agent tests are the spec for their subsystems. `tests/` holds only the
  layers that need a real binary: `server_preview.rs` (drives `bonsai serve`
  end to end), `acp_smoke.rs` (drives `bonsai acp` over stdio as an editor
  would), `surface_smoke.rs`, and `performance_baseline.rs`.

See [Development](development.md) for build/test workflow and extension
recipes.
