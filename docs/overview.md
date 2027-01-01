# Overview

Bonsai is a local coding agent for macOS and Linux, with a
[preview for Windows](getting-started.md#windows-preview). It can inspect a
project, plan a change, edit files, run tests and help you review the result.

- [Bonsai Desktop](desktop.md#install) starts the agent when you open a
  folder. Review workspace trust and connect a provider in the app.
- [Bonsai CLI](getting-started.md#install-the-cli) runs the agent directly.
  Use it in your terminal, a browser with `bonsai web`, an editor or CI.

Both interfaces share your history and settings. Install either one or both
from the [Bonsai website](https://bonsaicode.ai/#install). [Homebrew](getting-started.md#homebrew)
offers Desktop on macOS and the CLI on macOS and Linux. Debian and Ubuntu
users can also install and update either package with [APT](apt.md).

## Choose a provider

Switch models or providers during a conversation. The built-in catalog
defines 25 connections and uses [models.dev](https://models.dev) for
model information such as context windows and pricing. You can also add a
[custom connection](providers.md).

## The product contract

| Area | Promise |
| --- | --- |
| Coding loop | The agent advances through inspect/edit/run/diagnose/fix/verify/review without requiring the user to manually restart the loop after a normal failure. |
| Trust | Secrets never enter SQLite; credentials live in a protected file, the OS credential store, or session memory — your choice. Effectful actions are authorized before their first side effect. Sandboxes fail safely and explain their posture. |
| Correctness | Release-gating agent evals and a completion report that states what was and was not verified, derived from bonsai's own ledgers rather than the model's recollection. |
| Breadth | First-class Rust, TypeScript/JavaScript, Python, and Go workflows, with graceful grep/bash fallback for everything else. |
| Interfaces | Desktop, the terminal, the browser, headless mode, the local server and editor clients over ACP share permissions, budgets, persistence, cancellation, recovery, and completion semantics. |
| Extensibility | Trusted skills, custom agents, hooks, and MCP over stdio/HTTP — including authenticated remote MCP. |
| Operations | Reproducible signed releases, documented upgrades, diagnostics, and tested recovery from interruption and provider failure. |

## Feature map

**The agent.** A per-run turn coordinator drives provider calls and tool
execution. Non-conflicting tool calls run in parallel; conflicting ones
serialize. Provider failures retry with typed errors and `retry-after`
awareness, and a fallback model chain can take over a delegated run. A
self-review pass can re-check the agent's own diff before it reports done.
See [Architecture](architecture.md) and [Agents and modes](agents.md).

**Parallel work.** Subagents that only read run side by side. Related tasks can
run as one batch, and tasks that write each get a worktree of their own.
`/batch` (experimental) splits a goal into such tasks and puts the results
together after you approve the plan. Tasks across repositories leave separate changes for review. See
[Agents and modes](agents.md#tasks-that-write).

**From issue to pull request.** `bonsai work issue` starts from a GitHub issue,
`/finish` commits, and `/pr` opens a draft pull request and can have a failed
check repaired. `bonsai review --pr` reviews a pull request, and
`bonsai recheck` repeats the checks on a clean copy of the commit. Nothing is
pushed or posted without your confirmation. See
[Sessions](sessions.md#work-on-an-issue).

**Three controls, kept separate.** *Agent mode* picks the persona and tool set
(coding, plan, review). *Autonomy* picks which actions run without an approval
prompt (`ask` → `yolo`, with a destructive floor below `yolo`). The *sandbox*
picks what a spawned command is physically allowed to do (write confinement +
network denial via Seatbelt or Bubblewrap, with Landlock as a weaker Linux
fallback). See
[Autonomy and permissions](autonomy-and-permissions.md) and
[Sandbox](sandbox.md).

**Tools.** File read/write/edit with read-before-write freshness guards, shell
with risk classification, interactive PTY terminals, background tasks, search
(grep/glob), tree-sitter symbol tools, LSP-backed diagnostics,
web search and fetch with untrusted-content framing, todos, a plan canvas,
subagent delegation, skills, and persistent memory. See [Tools](tools.md).

**Context.** Cache-friendly context assembly, token accounting per provider
family, compaction, default-on task episodes that archive closed work into
compact cards restorable via `recall`, and a `/ctx` report that breaks the
window down. See [Context management](context.md).

**Persistence.** Sessions, transcripts, usage/cost ledgers, permission rules,
and settings live in SQLite under `$BONSAI_HOME` (default `~/.bonsai`), with
ordered migrations, automatic pre-upgrade backups, and rollback. Sessions
resume across restarts (`bonsai -c`, `/resume`). See [Sessions](sessions.md)
and [Compatibility](compatibility.md).

**Headless.** `bonsai -p "prompt"` runs one non-interactive agent turn with
`text`, `json`, or `stream-json` output under a versioned schema, budget
flags, and meaningful exit codes — the same permission engine as the TUI.
Mutating headless runs execute in detached recovery worktrees so the source
checkout is never touched mid-run. Managed subagent mode (`--report brief`)
lets another agent delegate a task and read back one small JSON object, with
caller-owned verification, a hard write scope, and a dedicated exit code for
questions. See [Headless mode](headless.md) and
[Recovery worktrees](recovery.md).

**Durable session goals.** `/goal <objective>` records an objective and its
lifecycle (`active`, `paused`, `blocked`, `usage-limited`, `budget-limited`,
`complete`) in SQLite, so work can be paused, resumed, replaced, or cleared
explicitly and the same record is readable by the TUI and by the server.
Completion needs evidence from the run — a typed claim inside a current goal
lease — not the model's optimism. See
[Slash commands](slash-commands.md#persistent-goals).

**Local server (preview).** `bonsai serve` exposes one canonical workspace over
loopback HTTP + Server-Sent Events: session create/list/resume/chat/interrupt,
pending-prompt answers, artifacts, and the goal controls above, behind
short-lived scoped bearer tokens, exact Host/Origin policy, and bounded
admission. It drives the same engine, workspace trust, sandbox, budgets, and
persistence as the TUI — there is no privileged server-only path — and every
response carries an `experimental-v0` marker. See [Server preview](server.md)
and [Server changelog](server-changelog.md).

**Editors (preview).** `bonsai acp` runs bonsai as an
[Agent Client Protocol](https://agentclientprotocol.com) agent, so editors
that speak ACP — Zed natively, VS Code through the ACP Client extension — drive
the same engine over stdio: streamed replies and reasoning, tool cards with
diffs, permission prompts, cancel, thread history, and model and autonomy
selectors. Authority stays in bonsai: threads start at `ask`, the editor can
raise autonomy only up to the level the operator saved, and client-supplied MCP
servers are refused. See [Agent Client Protocol](acp.md).

**Extensibility.** Layered `.bonsai/config.toml`, MCP servers (stdio +
Streamable HTTP + OAuth), lifecycle hooks (shell/HTTP/LLM-judge actions),
skills, custom agents, and custom themes — all discovered from conventional
directories, all gated behind workspace trust when they come from the project.
See [Configuration](configuration.md), [MCP](mcp.md), [Hooks](hooks.md),
[Skills](skills.md).

## What bonsai is not (yet)

Windows is a [preview without a sandbox](getting-started.md#windows-preview).
Full support and a stable (v1) server API are wanted but have no date. A
hosted service, an SDK, and a plugin marketplace are not planned. The local
server and the editor (ACP) surface ship now as previews, deliberately outside
the 1.0 stability contract. See the GitHub
[milestones](https://github.com/strozynskiw/bonsai/milestones) for the live
plan; shipped behavior is documented here and in the top-level README.
