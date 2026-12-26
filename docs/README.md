# bonsai documentation

Bonsai is a local coding agent for the terminal, desktop, browser and
editors. The CLI and Desktop each include the same Rust engine. This
directory covers both interfaces, the shared runtime and its integrations.
It follows the `master` branch, so a page can describe something that comes
with the next release. `/help` lists the commands your version has.

[Best practices](https://bonsaicode.ai/#best-practices) on the website sum up a
good workflow and ways to save time and tokens.

## Orientation

| Document | What it covers |
| --- | --- |
| [Overview](overview.md) | What bonsai is, the product contract, and a feature map |
| [Architecture](architecture.md) | Module layout, startup sequence, the agent loop, and the key abstractions |
| [Getting started](getting-started.md) | Installation, first-run onboarding, and the first task |
| [A Linux workspace over SSH](ssh-workspace.md) | Run a pinned CLI and keep the project and its history on a Linux host |
| [Debian and Ubuntu](apt.md) | Add the APT repository and install, update or remove either interface |
| [Distribution](distribution.md) | CLI and Desktop installs, shared data, Linux packaging and release checks |

## Using bonsai

| Document | What it covers |
| --- | --- |
| [Configuration](configuration.md) | `.bonsai/config.toml` layering, every recognized key, env vars, `/settings`, `/config` |
| [Providers](providers.md) | The built-in connections, wire transports, authentication, and credential storage |
| [Models](models.md) | The model catalog, `/model`, reasoning effort, shortcuts, custom model definitions, pricing |
| [Agents and modes](agents.md) | Agent/plan/review modes, subagents, parallel tasks and `/batch`, and custom agent definitions |
| [Tools](tools.md) | Complete reference for every built-in tool the model can call |
| [Slash commands](slash-commands.md) | Complete reference for every `/command` |
| [TUI guide](tui.md) | Layout, keybindings, the composer, transcript features, serenity mode |
| [Sessions](sessions.md) | GitHub issues and pull requests, repeated checks, session lifecycle, resume, budgets, and the usage ledger |
| [Runtime timing](timing.md) | The work/wait split, the clocks budgets consume, and where the breakdown is visible |
| [Context management](context.md) | Token accounting, compaction, task episodes, recall, and `/ctx` |
| [Memory](memory.md) | The persistent user/project memory stores and relevance-gated recall |
| [Theming](theming.md) | Built-in themes, custom palettes, the role contract, terminal color modes |

## Safety

| Document | What it covers |
| --- | --- |
| [Autonomy and permissions](autonomy-and-permissions.md) | Autonomy levels, command risk classification, permission rules |
| [Sandbox](sandbox.md) | OS command confinement: Seatbelt, Bubblewrap, Landlock, writable roots, network policy |
| [Security model](security.md) | Trust boundaries, workspace trust, untrusted content, credentials, redaction, release signing |

## Extending bonsai

| Document | What it covers |
| --- | --- |
| [Skills](skills.md) | On-demand instruction sets: format, discovery, built-ins |
| [Hooks](hooks.md) | Lifecycle hooks: events, actions, the wire protocol, trust |
| [Check a local UI](browser-check.md) | Playwright MCP, isolated browser profiles and test evidence |
| [MCP servers](mcp.md) | Model Context Protocol: stdio/HTTP transports, OAuth, namespacing, gating |
| [Language intelligence](language-intelligence.md) | Tree-sitter symbols, the repository map, managed language servers |

## Automation and operations

| Document | What it covers |
| --- | --- |
| [Headless mode](headless.md) | `bonsai -p` print mode, output formats, event stream, exit codes, CI recipes, managed subagent mode |
| [Desktop app and web UI](desktop.md) | Install and update standalone Bonsai Desktop, open projects with `bonsai ui` or run the browser UI with `bonsai web` |
| [Server preview](server.md) | `bonsai serve`: authenticated loopback HTTP + SSE, scopes, limits, artifacts, and the full event contract (experimental) |
| [Agent Client Protocol](acp.md) | `bonsai acp`: run bonsai inside ACP editors such as Zed, the event and permission mapping, and what ACP cannot carry (experimental) |
| [External ACP reviews](external-review.md) | Ask [Goose](external-review.md#review-with-goose) to review a staged diff offline or try the model-free Python example |
| [Server changelog](server-changelog.md) | Every breaking change in the `experimental-v0` server contract, with client migration notes |
| [Recovery worktrees](recovery.md) | Isolated runs, `bonsai recovery` commands, merging, and resolving conflicts |
| [Eval harness](eval.md) | The deterministic eval suite, graders, live mode, reports |
| [Troubleshooting](troubleshooting.md) | `bonsai doctor`, common failures, and where to look |
| [Compatibility and upgrades](compatibility.md) | The 1.x compatibility contract, upgrade backups, rollback |

## Contributing

| Document | What it covers |
| --- | --- |
| [Development](development.md) | Building, testing, style, adding tools and providers, releasing |

## Reading paths

- **New user:** [Getting started](getting-started.md) →
  [Autonomy and permissions](autonomy-and-permissions.md) →
  [TUI guide](tui.md) → [Slash commands](slash-commands.md).
- **Operator wiring bonsai into CI:** [Headless mode](headless.md) →
  [Recovery worktrees](recovery.md) → [Configuration](configuration.md) →
  [Compatibility](compatibility.md).
- **Agent delegating work to bonsai:** [Managed subagent
  mode](headless.md#managed-subagent-mode) →
  [Recovery worktrees](recovery.md) → [Compatibility](compatibility.md).
- **Building a UI on the server preview:** [Server preview](server.md) →
  [Server changelog](server-changelog.md) →
  [`examples/server_client.py`](../examples/server_client.py).
- **Security review:** [Security model](security.md) →
  [Sandbox](sandbox.md) → [Autonomy and permissions](autonomy-and-permissions.md) →
  [MCP servers](mcp.md) and [Hooks](hooks.md).
- **Contributor:** [Architecture](architecture.md) →
  [Development](development.md) → the topic doc for the subsystem you touch.

The top-level [`README.md`](../README.md) remains the quick tour;
[`AGENTS.md`](../AGENTS.md) is the working guide for coding agents in this
repository; GitHub
[milestones](https://github.com/strozynskiw/bonsai/milestones) and issues track
unfinished work.
