# Agent Client Protocol (ACP)

To have Bonsai start an ACP reviewer, see [Review with Goose](external-review.md#review-with-goose).
After setup, `bonsai review external goose --scope staged` previews the
patch and asks for an approval code before launching Goose.

`bonsai acp` runs bonsai as an [Agent Client Protocol](https://agentclientprotocol.com)
**v1** agent. An editor that speaks ACP, such as Zed's Agent Panel, spawns it as a
subprocess and talks JSON-RPC 2.0 over stdio, one message per line. stdout carries
only protocol traffic. Diagnostics go to stderr and the session log.

ACP is not a separate engine. Each request goes to the same session controller as
[`bonsai serve`](server.md), with the same runtime builder, workspace trust, sandbox,
budgets, storage and permission path as the TUI and headless mode. Like the server,
the adapter is experimental in 0.x.

Startup uses local model metadata immediately and refreshes Models.dev in the
background, so `session/new` does not wait for a catalog network request.
Warm MCP inventories also defer server connections until an approved tool call.
Set `BONSAI_LOG=info` to record `bonsai::startup` stage durations in the session
log; stdout remains JSON-RPC only.

## Zed setup

Build or install bonsai, then add it to `~/.config/zed/settings.json`:

```json
{
  "agent_servers": {
    "bonsai": {
      "type": "custom",
      "command": "/absolute/path/to/bonsai",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

Open the Agent Panel, start a new **bonsai** thread, and prompt it as usual.

- **Model.** Pick it from the model selector in the thread's toolbar. It lists
  every model of every connection authorized in bonsai, grouped by connection:
  the same list as the TUI's `/model`. A new thread starts on bonsai's current
  model, the one `/model` saved or `BONSAI_PROVIDER` selects. Switching applies
  to that thread only and is refused while a prompt is running. To add a
  provider, authorize it in bonsai (`/authorize`); Zed cannot.
- **Credentials** are bonsai's own: the keyring, or the connection's API-key
  variable in `env`. bonsai advertises no ACP auth methods.
- **Logs.** In Zed, `dev: open acp logs` from the command palette shows the raw
  traffic. bonsai's session log has the agent side; `bonsai doctor` shows where it
  is.

## Workspace and trust

The editor starts `bonsai acp` in the project directory. That launch directory is
the operator's choice, and it is always accepted as the session root, trusted or
not, exactly like running `bonsai serve` there. An untrusted directory runs in
restricted mode: no project config, hooks or project model definitions.

`session/new` and `session/load` also carry the client's `cwd`. bonsai uses a
`cwd` other than the launch directory **only if it is already a trusted bonsai
workspace**. Trust it first in [Desktop](desktop.md#workspace-trust)
or the `bonsai` TUI. Otherwise the request
fails with `-32602` and nothing is created. A client cannot point bonsai at a fresh
repository and inherit trust.

Every ACP thread starts at `ask`, the level `bonsai serve` uses, so every action
the rules mark `ask` produces a permission request. The **Autonomy** selector in
the thread toolbar (the ACP `autonomy` config option, category `mode`) offers
every level from `ask` **up to the level the operator saved in the bonsai TUI**,
which defaults to `balanced` when none is saved. The editor can never select
above that ceiling. `yolo` appears only for an operator who already saved `yolo`;
as in the TUI, it lifts project confinement, the destructive floor and
read-before-edit, while the OS [sandbox](sandbox.md) keeps its configured posture. The choice applies live to the thread's later tool calls and is not
persisted: a reloaded thread starts at `ask` again.

Sandbox posture, workspace trust and run budgets always come from bonsai's
configuration; no ACP request changes them. `session/set_mode` is not
implemented and returns `-32601`. `session/set_config_option` accepts only
`model` and `autonomy`; any other id, an unknown value, or a level above the
ceiling returns `-32602`.

## Sessions

| ACP | bonsai |
| --- | --- |
| `initialize` | Protocol v1; `loadSession: true`; prompt capabilities `embeddedContext: true`, `image: false`, `audio: false`; MCP `http: true`, `sse: false`; session capabilities `list`; no auth methods. |
| `session/new` | Controller `create` + `resume`: a durable session row and an execution claim, with no model call. The session id is bonsai's numeric session id as a string. The response carries the `model` config option (also on `session/load`). |
| `session/load` | Controller `resume` of a session in the same workspace, then the durable transcript is replayed as `session/update` (user, assistant and thought chunks, and finished tool calls with their diffs) before the response. |
| `session/list` | The workspace's sessions, newest first, as the TUI's resume list shows them (up to 200, one page). Title is the session summary or its latest prompt. A client `cwd` follows the same trust rule as `session/new`; without one, the launch directory is listed. This is Zed's thread history. |
| `session/prompt` | One controller message turn. It responds with `end_turn`, or `cancelled` after `session/cancel`. A failed run is a JSON-RPC error with a fixed, redacted message. |
| `session/cancel` | Controller `interrupt`: the run's token is cancelled and pending prompts are denied. Open tool calls end `failed` with "Interrupted", and the thread gets a short "Stopped." line. |
| `session/set_config_option` | `model`: the idle session is released and resumed with the new connection and model, the same claim path as `session/load`. `autonomy`: the session's live approval level, capped as above. The response carries both updated options. |

Editors run several threads over one agent process, so each ACP session gets its
own controller, the same one-session engine `bonsai serve` uses. Up to 8 sessions
stay loaded per connection. Past that, the least recently used **idle** session
is drained; a running one is never cancelled to make room. Prompting a drained
session returns `-32002`, and `session/load` brings it back. Each loaded session
owns its MCP connections; cached inventories defer those connections until an
approved tool call.

Session persistence is unchanged from the server. A session belongs to its
workspace, outlives the connection, and can be resumed from the TUI
(`bonsai -c <id>`) or loaded again over ACP, including from a new process. Closing
stdin drains every session and exits.

**Custom commands.** After answering `session/new` or `session/load`, bonsai sends
an `available_commands_update` listing the workspace's
[custom slash commands](slash-commands.md#custom-commands) (names without the
leading `/`, with the `argument-hint` as unstructured input). Project commands are
listed only in a trusted workspace. A prompt whose text starts with `/<name>` is
replaced by that command's expanded body before the turn starts; a command that
cannot be expanded fails the prompt with `-32602`. Nothing is sent when the
workspace has no commands.

Prompt content: text blocks are concatenated. `resource_link` blocks become `@uri`
mentions. Embedded text resources are inlined as fenced blocks labeled with their
URI. Images, audio and binary resources are refused with `-32602`.

**Editor MCP entries reference approved Bonsai configuration.** `session/new`
and `session/load` accept `mcpServers` only when each entry uniquely matches an
enabled server already allowed by Bonsai's global or trusted project config.
Stdio requires the same resolved executable and exact arguments; HTTP requires
the complete configured URL. Supplied environment variables and headers must
already exist with identical values in that configuration. Entries cannot
change credentials, working directories, tool allowlists or permissions. Bonsai
uses its configured server identity and runtime, even if the editor names it
differently. Unknown, changed, disabled or ambiguous entries fail with `-32602`
before starting a runtime. Legacy SSE entries remain unsupported.

Resource mentions (`@server:uri`) use the same untrusted attachment path as the
TUI. MCP prompt templates appear in `available_commands_update`, including live
catalog changes. `/mcp:<server>:<prompt>` returns a preview without calling the
model; submit the reviewed text in a subsequent prompt. See [MCP servers](mcp.md).

## Event mapping

Every `SessionEvent` kind that the HTTP contract publishes
([server-contract.json](server-contract.json) `event_kinds`) has exactly one ACP
carrier below. `cargo test` fails if a kind is missing here, if this table and the
code disagree, or if the sample projections in [acp-contract.json](acp-contract.json)
drift from what bonsai emits. The two surfaces cannot diverge silently.

| `kind` | ACP carrier | notes |
| --- | --- | --- |
| `reset` | `reconcile` | The live stream lagged. Tool calls still open are settled from a fresh snapshot. |
| `user_message` | `not carried` | The client renders its own prompt. `session/load` replays it as `user_message_chunk`; web image messages retain attachment names and dimensions as text, without exposing image bytes. |
| `message_delivery` | `not carried` | Goal follow-up queueing has no ACP equivalent. |
| `followup_message` | `not carried` | HTTP follow-up admission and delivery metadata. On load, only delivered follow-ups replay as user chunks; unsent input stays display evidence. |
| `assistant_delta` | `agent_message_chunk` | |
| `assistant_done` | `not carried` | Implied by the next update or the prompt response. |
| `assistant_draft` | `not carried` | ACP cannot retract text, so an answer arrives once it is final. |
| `assistant_draft_withdrawn` | `not carried` | |
| `reasoning_delta` | `agent_thought_chunk` | |
| `attempt_started` | `not carried` | |
| `attempt_discarded` | `not carried` | ACP cannot retract streamed text. Output of a discarded provider attempt stays visible. |
| `tool_started` | `tool_call` | `kind` from the tool (read/edit/execute/search/fetch/other), `locations` from its `path`, the raw arguments as `rawInput`. |
| `tool_output` | `tool_call_update` | Each `in_progress` update replaces the previous output preview with the last 64 KiB of the current preview. |
| `tool_result` | `tool_call_update` | `completed` or `failed`. Edits become `diff` content with whole `oldText`/`newText` rebuilt from the file and hunks, or hunk fragments when that cannot be done exactly. Command output is fenced text; the files a command changed are not repeated as diffs. |
| `inspection` | `not carried` | Supplemental web inspection references; editor tool updates keep their existing content. |
| `usage` | `not carried` | |
| `plan` | `not carried` | The plan canvas has no ACP form. |
| `todos` | `plan` | `todowrite` items become ACP plan entries. Cancelled items are dropped. |
| `goal` | `not carried` | |
| `completion` | `agent_message_chunk` | Only for a run that ends `failed`, `blocked` or `budget_exhausted`: one short notice line. The provider's error text stays in the session log. |
| `status` | `not carried` | |
| `notice` | `agent_message_chunk` | Only what your [hooks](hooks.md) decided or reported, as one line that starts with `Hook:`. Other notices remain in the saved transcript. |
| `error` | `agent_message_chunk` | The secret-redacted reason, shown as `**Error:** …` in the thread. A run that fails outright also ends the prompt with a fixed JSON-RPC error. |
| `interaction` | `session/request_permission` | See [Permissions](#permissions). |
| `interaction_resolved` | `not carried` | |
| `lifecycle` | `session/prompt response` | The run's terminal state settles the prompt. |

## Permissions

bonsai raises a permission request whenever its own policy asks. The client's
answer is the **only** thing that crosses the boundary, and it applies to one
pending prompt of the current run. A stale, forged, unknown or cancelled answer is
a denial.

| bonsai prompt | ACP options | mapping |
| --- | --- | --- |
| Command, web domain, extension tool, hook trust | `allow_once` (allow_once), `allow_session` (allow_always), `reject` (reject_once) | Allow once, allow matching **for this session only**, deny. |
| Command with supported variations | `allow_once`, `allow_session`, `allow_similar`, `reject` | `allow_session` stays exact. `allow_similar` covers the variations named in the option for this directory and session only. |
| File or anonymous HTTPS read | `allow_once`, `allow_session`, `reject` | Session covers the displayed targets and effects or HTTPS resource only. |
| One-time confirmation | `allow_once`, `reject` | A forged `allow_session` is refused. |
| Several commands in a row | `allow_once`, `ask_separately` (reject_once), `reject` | Allow exactly the listed commands once each, ask about each on its own, or deny all. |
| Sandbox escalation | `allow_once`, optional `allow_session` and `allow_similar`, `reject` | `allow_session` covers an exact escape. `allow_similar` covers only the additional access named in that option, which can be network only. Combined destructive confirmations are one-time only. |
| Single-select question | one `choice_<n>` per option (allow_once), plus `reject` | The chosen option, or no answer. ACP v1 offers no text field, so the browser and terminal's **Other…** and notes have no synthetic choice ID. |
| Multi-select question, or one that asks for text | not sent | Declined by bonsai. ACP v1 has no prompt for them. |

ACP v1 returns a selected option ID or cancellation. Reject declines the
action without an explanation because the response has no free-text field.

When a request has an origin, Bonsai identifies the caller in a separate
`toolCall.content` text block. Editors can show this beside the action, for
example `Requested by task 'parse', subagent batch (sub-1)`. The title still
carries the full action. The label does not change the scope of any choice.

No ACP answer writes a persistent project rule (`allow for project` or `never for
project`). Those stay TUI-only. A prompt attaches to the tool call that raised it
(`edit: path [workspace-write]` to its edit call, shell prompts to the latest shell
call). A prompt without a call, such as hook trust, gets its own tool-call card.

## Not available in this client

These bonsai features are deliberately not carried over ACP v1. Nothing is
substituted through a side channel. Use the TUI or [`bonsai serve`](server.md) for
them.

- **Goals**: `/goal`, goal follow-up queueing, goal pause and resume.
- **Plan canvas**: plan mode, plan sections and tasks, plan execution. Todo lists
  *are* shown, as the ACP plan.
- **Artifacts**: the server's artifact store.
- **Built-in slash commands**: only [custom commands](slash-commands.md#custom-commands)
  are offered (see Sessions). Any other text starting with `/` is sent to the
  model as a prompt.
- **Mode and settings switching**: agent/plan/review modes and reasoning
  effort. ACP sessions run in the coding agent with the model's saved reasoning
  effort. (Model and autonomy can be switched; see above.)
- **Usage, cost and budget display**, and the **completion report**.
- **Persistent permission rules** (allow or deny for the project), and
  **questions that take several choices or text**.
- **Retraction of discarded attempts**: text already streamed from a failed
  provider attempt stays in the thread.
- **Images and audio** in prompts, and unconfigured editor MCP servers.
- **Client file system and terminal**: bonsai uses its own sandboxed tools and
  never calls `fs/*` or `terminal/*`. Unsaved editor buffers are not visible to it.

