# MCP servers

bonsai connects to [Model Context Protocol](https://modelcontextprotocol.io)
servers over **stdio** (a spawned child process) or **Streamable HTTP**,
discovers their tools in the background, and exposes each as a namespaced tool the
model calls like a built-in — behind the same permission engine, with every
result framed as untrusted data.

Try [checking a local UI with Playwright](browser-check.md) for a complete example.

## Configuration

`[mcp.servers.<name>]` entries in [`.bonsai/config.toml`](configuration.md)
(project entries replace same-named global ones wholesale; project config
requires [workspace trust](security.md#workspace-trust)):

```toml
# Local filesystem server over stdio.
[mcp.servers.filesystem]
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "./docs"]
capabilities = ["read"]          # declared read-only ⇒ lower risk tier
batching = "path_scoped"         # opt out of the serialized default
allow_tools = ["read_file", "list_directory", "search_files"]
timeout_secs = 20

# Remote docs server over Streamable HTTP.
[mcp.servers.context7]
transport = "http"
url = "https://mcp.context7.com/mcp"
headers = { Authorization = "Bearer ${CONTEXT7_API_KEY}" }  # env-expanded at connect, never stored expanded
capabilities = ["network"]

# OAuth-protected remote server — no token in this file; run /mcp auth workspace.
[mcp.servers.workspace]
transport = "http"
url = "https://mcp.example.com/mcp"
# oauth_client_id = "bonsai-public-client"   # optional; may be a Client ID Metadata Document URL
# oauth_scopes = ["mcp:tools"]
capabilities = ["read", "write", "network"]

# Parked entry — kept but not connected.
[mcp.servers.github]
transport = "stdio"
command = "docker"
args = ["run", "-i", "--rm", "-e", "GITHUB_TOKEN", "ghcr.io/github/github-mcp-server"]
enabled = false
```

| Field | Required | Meaning |
| --- | --- | --- |
| `transport` | yes | `"stdio"` or `"http"` |
| `command`, `args`, `env`, `cwd` | stdio | how to spawn; `${VAR}` in `env` expands at connect time |
| `url`, `headers` | http | endpoint + headers (`${VAR}`-expanded the same way) |
| `oauth_client_id`, `oauth_scopes` | http, optional | public client id (or Client ID Metadata Document URL) and scopes for servers without dynamic registration; no client secret is ever stored |
| `enabled` | no | default `true`; `false` parks the entry |
| `allow_tools` | no | tool-name allowlist; empty exposes every discovered tool |
| `capabilities` | no | any of `read`, `write`, `network`, `shell`, `irreversible`, `untrusted_output` — see below |
| `batching` | no | `"serialized"` (default) or `"path_scoped"` |
| `timeout_secs` | no | per-call timeout, default 30; see [long-running tasks](#long-running-tasks) |

## Namespacing and identity

- Wire name: `mcp__<server>__<tool>` (clamped to 64 chars with a hash suffix
  when needed). Dotted id `mcp.<server>.<tool>` is the human-facing identity
  used in permission rules, hook matchers, and `/mcp` output; the model can
  address either form.
- A wire-name collision with a built-in (or an earlier server) **visibly
  degrades** the losing server instead of shadowing or crashing.
- First-time discovery runs in the background, concurrently across enabled
  servers with a 10 s bound per server. It never holds up the TUI or a new
  session. The composer shows `loading MCP (N)` and `/mcp` shows each server
  as loading. Undiscovered tools are unavailable; each server publishes its
  tools when ready, and the next model turn can use them without restarting.
  A slow or failed server does not hold up the others. Tool schemas are cached privately under `$BONSAI_HOME/mcp-tools/`,
  scoped to the workspace, server configuration, provenance and allowlist.
  Warm launches register those schemas without starting a process or making
  an MCP network request; the first approved tool call connects and checks
  the live inventory. A changed inventory refreshes the cache and the next turn
  receives its new schemas. Calls using removed or changed schemas fail closed. Broken or incompatible cache
  files fall back to discovery; deleting the directory forces rediscovery.
  Tools register in sorted `(server, tool)` order so the prompt suffix stays
  byte-stable. Cache files contain tool metadata, never transport config or
  credentials.
- **Tool scopes stay enforced.** Coding, plan, review and the assembled SMOL
  registry receive loaded MCP tools. Custom personas and custom subagents
  must list them in `tools:`; built-in delegated subagents stay read-only
  without MCP grants. Each model turn freezes its schemas and dispatch
  together, so a tool finishing discovery mid-turn becomes available on the
  next turn. A delegation that explicitly needs a tool still loading must
  wait; a delegated run freezes its granted capabilities at launch. Every call
  passes the same permission gate described below.

## Trust and gating

- **Always untrusted.** Every result — success or error — is wrapped in the
  [untrusted-content frame](security.md#untrusted-content-stays-data)
  before the model sees it. Non-text content blocks (images, audio,
  resources) are dropped with placeholders.
- **Capabilities drive the risk tier.** Capabilities are *your*
  declaration, never the server's: all-`read` ⇒ Low (auto-runs at
  `balanced`); any `write`/`network`/`shell`/`untrusted_output` ⇒ High;
  `irreversible` ⇒ Destructive (always-ask floor); **undeclared ⇒ High and
  serialized** — the most cautious posture. `batching = "path_scoped"` is
  honored only when capabilities are within `{read, write}`.
- **Approvals bind to the declaration.** A remembered grant is keyed to the
  server's display id + declared capabilities + the tool's full input
  schema. A config privilege change *or* a remote schema change invalidates
  it and re-prompts. Argument previews in prompts are redacted and bounded.
- Permission rules for MCP use `kind = mcp` and match dotted ids
  (`mcp.filesystem.*`) — a separate namespace from bash and domain rules.
- Stdio servers spawn inside the [sandbox](sandbox.md) wrapper when active.

## Questions from a server

A server can ask you something while one of its tools runs, such as which
environment to deploy to (MCP form elicitation). Bonsai shows each field of the
form as a question that names the server, in the terminal, the browser and the
desktop app. Over ACP only a question with one choice can be shown.

- The answer goes to the server, not to the model. `Don't answer` declines the
  form, and closing the question cancels it. The server decides what happens
  next.
- A form that wants a password, token, key or one-time code in a text field is
  refused without asking, and Bonsai tells you so. Put such values in the
  server's configuration. Typed text that looks like a live key is not sent.
- A server can only ask while one of its tools is running. Its question goes
  away when that call ends or is interrupted.
- The time you take does not count towards `timeout_secs`. In a
  [goal](slash-commands.md#persistent-goals) an unanswered question is cancelled after the goal's question
  time; Bonsai never makes up an answer.
- `bonsai -p` cannot ask, so servers are told that questions are unavailable.

Bonsai does not open web links for a server (URL elicitation), and does not
offer it your models (sampling) or folders (roots).

## Long-running tasks

A server that supports the MCP tasks extension can turn a long call into a task,
such as a CI run. Bonsai follows it to its result, and the tool card shows the
server's progress message.

- `timeout_secs` then limits each request to the server, not the whole task. A
  task is stopped after 6 hours.
- Interrupting the turn also asks the server to stop the task.
- A task can ask questions, with the same rules as above.
- Three failed status requests in a row count as a lost task, and the call fails.
- Tasks do not continue after Bonsai closes.

## Resources and prompt templates

Attach text resources with `@server:uri`, for example
`Summarize @docs:docs://getting-started`. Use `@{docs:docs://a path}` for a URI
containing spaces. Completion uses the discovered resource list; `/mcp resources
docs` connects a cached server on demand. Resources pass the server's declared
capability and permission gate (`mcp.<server>.resource`) and remain inside an
untrusted-content frame. A URI never grants local filesystem access. Mentions
inside fetched content are not expanded. Loading is cancellable and displays
progress; it does not block Bonsai startup. Text is limited to 64 KiB per resource
and 256 KiB combined file/MCP attachments per turn; binary resources are refused.

Prompt templates appear as `/mcp:<server>:<prompt>` commands. Supply arguments
as `subject=Rust` or, for values containing spaces, a JSON object:

```text
/mcp:docs:review {"subject":"Rust ownership"}
```

Required, unknown and non-string arguments are checked before fetching. Prompt
fetches use `mcp.<server>.prompt` permission gating. In the TUI the result is
shown in the transcript and placed in an empty composer for editing: **review it
and press Enter to submit**. Fetching alone never calls the model. In headless
and ACP surfaces it returns a preview for a subsequent user submission. Remote
roles are rendered as template text, never inserted as system or assistant
history. Templates are text-only and limited to 64 KiB.

## Live catalogs

Servers advertising list changes refresh tools, resources and prompts without
`/mcp reload`. Older protocol versions use list-changed notifications; MCP
2026-07-28 uses the negotiated subscription stream. Notifications are coalesced,
refreshes are bounded, and failed refreshes retry while stale tools are blocked.
Resource/prompt discovery failures are reported independently. Each model turn
keeps an immutable tool snapshot; replacements and removals affect the next
turn, and stale calls fail before dispatch. Schema changes invalidate remembered
tool approvals. Disabling a server still blocks every surface immediately.
Warm startup remains offline: resource and prompt metadata load at the first
connection, while cached tool schemas are available immediately.

## OAuth

`/mcp auth <server> [file|keyring|session]` runs the MCP
protected-resource/authorization-server discovery flow:

- Requires advertised **S256 PKCE**; every endpoint must be HTTPS or
  loopback. Sends audience-bound resource parameters.
- Uses the configured public `oauth_client_id` (including Client ID Metadata
  Document URLs) when the authorization server has no dynamic registration;
  otherwise registers bonsai dynamically.
- A loopback callback (`http://127.0.0.1:<port>/callback`) completes an
  ordinary local-browser flow automatically (10-minute window). When the
  browser is on another machine, copy its final redirect URL and run
  **`/mcp callback <server> <redirect-url>`** in the original bonsai
  process.
- Tokens are stored through the same protected-file / OS-keyring /
  session-only boundary as provider credentials — never in SQLite or config
  files — keyed per server *and* endpoint. Access-token expiry refreshes
  automatically when a refresh token exists; a failed refresh leaves only
  that server visibly failed and points back to `/mcp auth`.
- **`/mcp revoke <server>`** uses the server's RFC 7009 revocation endpoint
  when advertised, then always removes the local login.
- A static `Authorization` header remains supported and takes precedence for
  that server; remove it before switching the entry to OAuth.

## Commands

- **`/mcp`** — status for every configured server (state, provenance,
  capabilities, tool count), as an interactive modal in the TUI.
- **`/mcp import`** — add servers from Claude Code or Codex (see
  [Importing servers](#importing-servers)).
- **`/mcp tools <server>`** — discovered tool names and descriptions.
- **`/mcp resources <server>`** — list text resource attachments.
- **`/mcp prompts <server>`** — list prompt templates and required arguments.
- **`/mcp:<server>:<prompt> [name=value ...]`** — fetch a draft to review.
- **`/mcp enable|disable <server>`** — turn a server off **for good** (see
  [Turning a server off for good](#turning-a-server-off-for-good));
  `--session` keeps the old session-only toggle.
- **`/mcp reload <server>`** — drop and reconnect one server.
- **`/mcp auth | callback | revoke <server>`** — the OAuth flow above.

`bonsai doctor --online` probes enabled servers' reachability; results
report only service names, versions, and pass/fail.

## Importing servers

`/mcp import` lists the servers set up in Claude Code and Codex, and
`/mcp import <server>...` (or `all`) adds them to bonsai. It reads
`.mcp.json` and `.codex/config.toml` in a trusted project, `~/.claude.json`,
and `~/.codex/config.toml`, and never changes those files. `CLAUDE_CONFIG_DIR`
and `CODEX_HOME` are respected.

- Servers from the project's files go to `.bonsai/config.toml`, the others to
  `$BONSAI_HOME/config.toml`. `--global` or `--project` picks one yourself.
- A name bonsai already has is reported and left alone. When both programs have
  a server of the same name, `--from claude` or `--from codex` picks one.
- **Keys are not copied.** `${VAR}` references stay. A value written in the file
  is copied only when it is plainly harmless, such as `true` or a log level;
  otherwise the entry reads an environment variable, and bonsai tells you which
  one to set.
- A server that bonsai cannot run as it is, or with a key inside its command or
  address, is listed with the reason.

Restart bonsai to connect the new servers. They ask for the same permissions as
any other server.

## Turning a server off for good

`/mcp disable <server>` (and `Space` on the `/mcp` modal) writes the server's
name to a persisted disable list, so it is **not connected at all** on the
next launch — no process spawned, no tools registered, no tools offered to the
model:

```
.bonsai/mcp.disabled        # this repository, committed with it
$BONSAI_HOME/mcp.disabled   # every project
```

One name per line; blank lines and `#` comments are ignored. `enabled = false`
in config still works and is equivalent for loading, but that entry disappears
from `/mcp` entirely, while a listed server stays visible as
`disabled (persisted)` so it can be turned back on:

- The list lands in the scope that **declared** the server: a global
  `[mcp.servers.*]` entry is disabled for every project, a project entry for
  that repository. A server declared through `BONSAI_CONFIG` is not rewritten;
  use `--session` there.
- The disable takes effect immediately for the running session as well — the
  loaded tools retain their schemas, but calls fail closed with `MCP server '<name>' is disabled`.
- Dropping a session cancels pending discovery. Reload and online diagnostics skip disabled servers.
  Reload and OAuth setup ask you to wait while first-time discovery is still
  loading; failed first discovery can be retried by restarting Bonsai. OAuth completion preserves
  the disable until the server is explicitly re-enabled.
- `/mcp enable <server>` clears the global entry and any trusted project entry. A server disabled at
  startup has no tools in this session, so it reconnects on the next launch
  (both the message and its `/mcp` row say so).
- `--session` (`/mcp disable <server> --session`) still parks a server for the
  current run only, leaving the lists untouched.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Hub, discovery, registration | `src/mcp/mod.rs` |
| Persisted disable list | `src/mcp/disabled.rs` |
| Resources, prompts and live catalog refresh | `src/mcp/surface.rs` |
| Transport clients | `src/mcp/client.rs` |
| Tool calls, input rounds and tasks | `src/mcp/call.rs` |
| Questions from servers | `src/mcp/question.rs` |
| The dynamic tool wrapper | `src/mcp/tool.rs` |
| OAuth | `src/mcp/auth.rs` |
| Capabilities → policy | `src/extension/capabilities.rs` |
| Shared gate & status registry | `src/extension/gate.rs`, `src/extension/status.rs` |
| `/mcp` command | `src/commands/mcp_cmd.rs` |
| Import from Claude Code and Codex | `src/mcp/import.rs`, `src/commands/mcp_import.rs` |
