# Tools

The model acts through tools. Each tool declares an **effect policy** for
authorization and a **parallel policy** for scheduling.

The coding registry includes `read`, `edit`, `write`, `bash`, `terminal`,
`glob`, `grep`, `todowrite`, `tasks`, `skill`, `question`, `webfetch`,
`set_session_title` and `start_new_plan`. Depending on configuration it
also offers `agent`, `websearch`, `recall`, `memory_write` and `peers`.
Planning and subagent profiles include `git`, `project_info`, `symbol_search`,
`read_region` and `read_symbol`. The `apply_patch` implementation belongs
to the custom subagent registry. The list of tools grantable through agent
frontmatter is narrower and lives in `src/tool/agent/catalog.rs`.

## `discover_tools`

Search by `query` for a tool name, server or advertised capability such as
`background jobs`. Up to eight matching schemas load on the next model turn.
Discovery covers `webfetch`, `tasks`, `terminal`, `question`, `recall`,
`memory_write`, `peers`, `plan_*` and MCP tools when present. Ordinary planning
exposes `question` and the plan tools up front. Granted tools remain callable
by name even before discovery. Discovery never expands the registry.

The initial `/batch` draft starts with `question`, `plan_replace_draft` and
direct inspection. The planner can discover `agent` for broader research
and load the other plan tools for revisions. Both the draft and its writers
load Git and symbol inspection tools on demand. Writers can also discover
`project_info`. This keeps each worker's first request smaller.

On the initial split only, the built-in `plan_replace_draft` schema
accepts an optional `request_review` boolean. A single successful call
with `true` can end planning with a local review invitation if the plan
is complete and still current. This flag grants no permission to run
the plan. Ordinary plan edits keep their existing schema.

## Concepts

Each tool declares one of these effect policies.

| Policy | Meaning |
| --- | --- |
| `ReadOnly` | Reads without changing project state |
| `LocalState` | Manages Bonsai state and interaction. Code execution such as `terminal send` still requires authorization |
| `SelfAuthorized` | Builds a typed action plan and authorizes it before the first side effect |
| `Delegated` | The child's tools enforce their own contracts |

**Parallel batching** lets non-conflicting calls in one turn run concurrently.
The scheduler in `src/agent/batching.rs` serializes conflicts.

- `ReadPath` — read-only, conflicts only on overlapping paths.
- `WritePath` — write-scoped to a path (in yolo these serialize globally).
- `GlobalWrite` — serializes against everything (shell, UI-blocking, shared
  state).
- `ParallelBash` — `bash` with `parallel:true`/`run_in_background:true`;
  batches only with other parallel bash calls.
- `Independent` — no path conflicts (`git`, `project_info`, `skill`, web tools).

Path conflicts use prefix overlap. Scheduling includes accepted aliases,
Markdown link targets and each root in a multi-path grep. Any call with
unparseable arguments, an unknown name, or a matching blocking `PreToolUse`
hook is serialized defensively.

**Registries.** Five profiles control tool availability and order.
**Coding** exposes the core editing tools. **Planning** provides reading and
the plan canvas. **SMOL** keeps a minimal set for small models; the
tiny [work mode](context.md#work-modes) takes four tools from it.
**Built-in subagents** get a read-only core. **Custom subagents** can also
receive explicit grants. Tool ordering stays stable across restarts for
prompt caching. See [Agents and modes](agents.md).

**Output** includes text, images, read evidence, edit diffs, command results,
usage metadata and activity markers for background work, subagents and waits.
Skills return `TrustedContext`, which may become instructions. Bonsai frames
`UntrustedContext` as data, including web, MCP, recall and grep content.
The normal output path redacts sensitive textual fields before delivery.

---

## Reading and navigation

These tools are `ReadOnly`. Paths stay inside the project root and the
[folders you opened](#folders-outside-the-project).
On Unix, Plan turns can also read explicitly attached documentation via `read_docs`.

### `read`
Read a file or directory. Files return line-numbered content and record
**read evidence** (digest, mtime, coverage) into the read tracker — the basis
of the read-before-write guard. Directories return listings or a tree
(`depth` 1–6).

- Params: `path` (required), `offset` (1-based), `limit` (≤1000 lines),
  `depth`.
- Caps: 30,000 chars per read; an adaptive first window (~100 requested
  lines) may expand to a small whole file; files >10 MiB are paged
  line-by-line and marked as *partial* reads (a partial read does not satisfy
  the write guard); long lines clipped at 4000 chars; directory listings
  capped at 200 entries / 300 tree entries.
- Supported images up to 32 MiB can be read from disk. Bonsai fits the
  attachment to 5 MiB and 8,000 pixels per side, reporting any downscaling
  or inability to attach it. SVG files are read as source text.
- A PDF returns its text with page numbers. `offset` and `limit` then count
  pages, at most 20 per call, and the result names the next page. Scanned pages
  have no text and say so. Files over 32 MiB, files that need a password and
  damaged files give an error. A separate process with limits on time and memory
  parses the file.
- A Jupyter notebook (`.ipynb`, format 4) is shown as numbered cells with their
  type, source and shortened text outputs. Images are named but never included.
  `offset` and `limit` count the lines of this text.

### `read_docs`
External documentation folders require Unix. On other platforms, mention
a file in the project or paste the relevant text.

Use an absolute `path` under a directory attached by the user for the current
Plan turn. Set `operation` to `list`, `read` or `search`. Search requires
a regex `pattern`. List and search accept a relative `glob`, and reads accept
`offset` and `limit`. The planner sees the tool only after a directory opens
successfully. Attach the directory again for a later turn. A remembered
path does not grant access.

### `read_region`
Read an exact 1-based line range (`path`, `start_line`, `end_line`). Use
after `symbol_search` when a whole-file read would be too large. Regions
are for text. For an image, PDF or notebook, use `read` to attach the
image, extract the requested pages or see the cells.

### `read_files`
The parallel planner and built-in batch writers can inspect several
files in one turn. The default coding agent can also group reads on
Codex Responses Lite, which accepts one tool call per reply. With
configured hooks, a fallback provider, a custom persona or a reduced
tool set, ordinary coding keeps its individual reads.

Use one call with two to eight distinct relative paths, for example
`{"paths":["src/list.rs","tests/list.rs"]}`. Each becomes a separate
`read_region` in that agent's checkout. For two to four files it requests
the first 100 lines of each. For five to eight paths, each file gets
up to 50 lines and files over 12 KiB need a separate read.

During the initial split and in built-in batch writers, put the shared
requirements first. The first file gets up to 200 lines in a group of
five, 150 in a group of six, or 100 in a group of seven. The 12 KiB cap
still applies. For example, to inspect a 120-line spec and 13 short
files, read the spec with five files, then the remaining eight.
Two groups of seven would miss the last 20 lines of the spec.

Oversized files or results, denied reads, missing files and non-text
inputs give no read credit. A file that cannot be read as text does
not block the rest of the group. Results stay in order.
Use `read` for the whole file before replacing a longer one.

### `read_symbol`
Read the body of one named symbol (`path`, `query`, optional `kind`) via the
built-in tree-sitter extractors — Rust, TypeScript/JavaScript, Python, Go.

### `grep`
Regex content search. Params: `pattern` (required), `path` (space-separated
for multiple), `glob`, `type`, `mode` (`files_with_matches` default,
`content`, `count`), `multiline`, `limit`, `context_lines` (≤20),
`max_chars` (default 30,000). Only visible file contents in `content`
mode contribute partial read evidence. Counts, paths and files hidden by the
output cap give no read credit.

The `glob` filter applies relative to each search root. Use `**/*.rs` to
include Rust files or `!**/tests/**` to exclude test directories. Use `!!`
for a literal leading `!`. Exclusions leave the path, file type and ignore
rules in effect.

### `glob`
File-name pattern matching (`pattern` required, `path`, `limit`), sorted
newest-first, gitignore- and hidden-aware.

### `symbol_search`
Tree-sitter symbol definitions across the project (`query`, `kind`, `path`,
`glob`, `language`, `limit`); cheap outline of a file with `path=<file>`.
Output capped at 20,000 chars.

### `git`
Read-only git: `op` ∈ `status | diff | log | blame | show`, with `path`,
`target`, `staged`, `stat_only`, `limit` (log ≤200). Mutation ops are
rejected — pushes and commits go through `bash` where risk classification
applies. A path filter can include a deleted file. An empty staged diff
indicates when unstaged changes remain.

### `project_info`
Compact orientation: cwd, ecosystems, git summary, steering files, available
tools, likely commands. Set `include_git: false` to skip Git subprocesses.
Each registry binds its own instance,
so a subagent's `project_info` advertises only its own toolset.

In a Cargo workspace it also lists the packages, their folders and which of them
use each other. Bonsai reads this from the manifests and never runs Cargo for it.

### Folders outside the project

Work often needs a look at another repository: the API a page calls, or a
shared library. Open its folder for reading:

```sh
bonsai --add-dir ../api
```

or, in a running session, `/add-dir ../api`. `/add-dir` alone lists the open
folders and `/add-dir remove ../api` closes one. The option works with
`bonsai -p` too and can be repeated.

- `read`, `read_region`, `read_symbol`, `grep`, `glob` and `symbol_search` work
  there and show full paths. Files with credentials still ask first.
- Nothing else changes. Edits stay in the project, shell commands that reach the
  folder follow the usual [approvals](autonomy-and-permissions.md), and its
  `AGENTS.md`, `.bonsai` configuration and memories are not loaded.
- To have something changed there, trust that repository too. A subagent then
  [works in a copy of it](agents.md#tasks-in-another-repository), and you apply
  the result.
- A folder has to be separate from the project. Folders that contain the project
  or your home folder, credential stores such as `~/.ssh` and Bonsai's own data
  are refused.
- Folders opened with `/add-dir` are saved with the session and come back when
  you resume it, also in the browser. A fork starts without them. Folders from
  the command line belong to that launch.
- Only the terminal and the command line can open a folder. `bonsai serve` has no
  request for it.

---

## File mutation

All `SelfAuthorized` through one shared guard: path confinement,
**read-before-write** (the file must have been read this session, and be
unchanged since — digest/mtime/length), workspace write-lock acquisition,
`PreFileWrite`/`PostFileWrite` hooks, then a typed action-plan authorization.
The read requirement depends on autonomy. Successful mutations return `Edit {summary, diff}`
so the TUI renders a diff card.

### `write`
Create or overwrite one file (`path`, `content`). Creates parent
directories; overwriting an existing file requires a full, current read when guarded; emptying a
non-empty file is classified as a truncation effect. Replayed elision markers
(from compacted history) are rejected as content. A Jupyter notebook can be
given as its JSON or as cells, each below a `# %% new cell [code]` or
`# %% new cell [markdown]` line.

### `edit`
Exact-string replacement: single `old_string`/`new_string`, an `edits` array
applied atomically, or `replace_all`. Empty `new_string` deletes text. Rich
recovery paths repair near-miss matches and common argument mistakes.
A failed edit can suggest a nearby file or matching lines. Check the target
before retrying a deletion. When an array fails, the error identifies the
zero-based index and none of its changes are written.
Targeted changes preserve partial coverage until the whole file is read.

In a Jupyter notebook, `edit` and `apply_patch` work on the text that `read`
shows, and the diff is about cells too. Inserting a `# %% new cell [code]` line
adds a cell, and removing a cell's header with everything below it deletes the
cell. Cells that did not change keep every byte, and removing an output clears
it. An output cannot be rewritten.

When a worker can still see its single `edit` call, Bonsai can replace
a repeated block in the result with its line range. For example,
`2-5: excerpt repeats new_string lines` refers to the displayed excerpt.
The file diff and stored tool result stay intact.

### `apply_patch`
One V4A patch (`*** Begin Patch` … `*** End Patch`) creating/updating/moving/
deleting several files atomically — if any hunk fails, nothing is written.
The guard accepts a partial read for targeted updates. Deleting a file
requires a full, current read. Patch calls serialize globally.

---

## Command execution

### `bash`
Execute a shell command from the project root (or `workdir` within it) with
persistent shell state (`cd` carries over between calls).

- Params: `command` (required), `timeout` (1–900 s; defaults 45 foreground /
  900 background or interactive), `workdir`, `run_in_background`, `interactive`, `parallel`.
- **Risk-classified per command**, not per tool: each command (and every
  segment, substitution, and redirect inside it) is classified into
  read-only/low/medium/high/destructive, then gated by the current
  [autonomy level](autonomy-and-permissions.md) and permission rules, run
  under the [sandbox](sandbox.md) when active, and wrapped by
  `PreBash`/`PostBash` hooks.
- Output: in-memory cap 30,000 chars; beyond that the full output spools to
  `.bonsai/tool-output/` and the model receives a bounded preview plus a
  pointer to the spool file — output is annotated, never silently amputated.
  The folder ignores itself in Git, so saved output never counts as a
  project change.
- `run_in_background: true` returns a `bg-N` task id (see `tasks`).
  `parallel: true` allows concurrent execution but does not update the
  persistent cwd. `interactive: true` allocates a PTY and returns a `pty-N`
  id (see `terminal`). An `escape_sandbox` argument requests a one-off,
  user-approved unconfined run (foreground only; never persisted).
- Recognized simple `cat` commands can record full coverage. `head`, `tail`
  and `grep` contribute partial evidence for their file operands. So does a
  `cat`, `head` or `tail` inside a longer command such as `ls; cat a.txt`.
- Exit 141 from a read-only pipeline into `head` counts as success: `head` had
  enough and stopped the programs before it. A read-only `grep` or `rg` that
  finds nothing also succeeds and says `No matches.` With `-q`, the exit code
  stays as it is.

### `terminal`
Control the interactive PTYs started by `bash interactive:true`:
`action` ∈ `list | read | wait | send | resize | interrupt | stop`.
Supply `terminal_id` for every operation except `list`. Send accepts `input`
(≤8 KiB, secret-looking input refused) and `append_enter`. Resize accepts
`rows` and `cols`. Wait accepts `observed_version`, `output_threshold` and
`wait_seconds` up to 60. PTY output is redacted and framed as untrusted command data.
A resumed session marks previously running PTYs as lost rather than
pretending to reattach.

### `tasks`
List/wait/tail/stop background work: `bg-N` bash tasks, `pty-N` terminals,
and `sub-N` background subagents. Only Bash and terminal tasks support
`stop`. Waits reject `wait_seconds` above 60. In the interactive TUI, waiting on a
concrete `bg-N` parks atomically at its current semantic version and wakes the
model once when the process finishes; output progress continues in the TUI
without provider turns. `output_threshold` can request an earlier semantic
wake.

---

## Delegation

### `agent` (alias `task`)
Delegate a focused sub-task to a subagent; only its final conclusion returns
to the parent conversation. Params: `agent` (name), `prompt`,
`run_in_background`, or `tasks` for [2–16 related tasks](agents.md#subagents)
in one call. Built-in subagents (`explore`, `review`, `research`,
`security-review`) are read-only; custom agents get only their
frontmatter-granted tools. Each confirmed read-only delegation counts as a
read of the entire checkout until it finishes, even in the background.
Write-capable and unresolved targets serialize, except the tasks of one call:
each that writes gets [a worktree of its own](agents.md#tasks-that-write). Results carry nested token
usage and delegated read evidence. Subagents cannot spawn subagents. See
[Agents and modes](agents.md).

---

## Planning, state, and interaction

These tools coordinate session state and user interaction.

### `todowrite`
Replace the full `todos` array, preserving tasks you want to keep. Each item
needs nonblank `content` and a `status` of `pending`, `in_progress`,
`completed` or `cancelled`. At most one item can be `in_progress`. The
tool reports dropped unfinished work and skips identical updates.

### `question`
Supply `question` and 2–4 `options` with distinct, nonblank `label` values
and optional `description` text. Use `header` for a short title and
`multi_select` for multiple answers. `wait_for_answer` defaults to false, so
independent work goes on, and to true while planning and for delegated agents.
On timeout, Bonsai assumes `recommended_index` (zero-based, default 0).
`timeout_seconds` accepts 1–3600 and defaults to 60 in goal mode. Outside it,
only the user can [turn timeouts on](configuration.md#questions). An assumed
answer never grants permission.

### `set_session_title`
Set a distinct, nonempty `title` of at most 80 characters, usually 3–8 words.
Use `episode_action: new_topic` to close the current
[task episode](context.md#task-episodes) for a new goal or `same_topic`
to rename the current one.

### `peers`
Inter-agent coordination between concurrent bonsai sessions in the same
project: `list`, `send` (bounded, redacted, rate-limited), `wake_when_done`,
`claim`/`release` advisory claims. Include `session_id` for a direct message
or a wake request. Omitting it on `send` broadcasts to all peers. See [Sessions](sessions.md#peer-sessions).

### `memory_write`
Use `action: save` with `tier` (`user` or `project`), `type`, `description`
(≤160 chars) and `body`. Pass an existing `name` to update an entry.
Saves return a diff. Use `action: forget` with `name` to delete an entry.
An explicit tier confines deletion to that store. When both stores have
the same name, the tier is required. See [Memory](memory.md).

### `recall`
Page archived context back in: `{episode: N}` restores an archived episode's
real messages/tool outputs (cursor-paged, ~20,000 chars/page);
`{query: …}` searches this session's transcript and archives. Recalled
content returns inside an untrusted-data frame — historical data, not
instructions.

### `skill`
Load the full instructions of a skill named in the prompt's Skills index.
Returns `TrustedContext` — skills are trusted operator/project content, the
only tool output that may be promoted to instructions. See
[Skills](skills.md).

### `start_new_plan` (coding registry only)
The lever a coding turn uses to start fresh planning work on the plan canvas.
Absent from the planning profile, subagents, and SMOL.

### `goal_complete` (only while a goal is active)
Call alone after all other work to claim completion of the active
[goal](slash-commands.md#persistent-goals). Supply nonblank `evidence` up to
4,096 characters. After the tool accepts a claim, give the user a final
answer. A duplicate claim prompts a reminder. Repeating it again without
an answer or new work stops the run. A missing answer alone pauses the goal.
Existing blockers still apply. The completion gate checks outstanding work
and verification before the goal closes.

### Plan-canvas tools (planning registry only)
Four `plan_*` tools maintain the live plan canvas:

| Tool | Operations |
| --- | --- |
| `plan_replace_draft` | write the whole draft atomically: title, sections (with a non-empty `Implementation details`), and flat tasks or phases; review findings are preserved |
| `plan_patch_section` | `replace`, `append`, `prepend`, `replace_text`, `remove`, `move` one section by heading |
| `plan_tasks` | `insert` (requires `phase` for a phased plan), `update`, `remove`, `check`, `uncheck` a task; `remove_phase`, `move_phase` |
| `plan_findings` | `add`, `associate` (link to a task), `resolve` a review finding; findings are kept on record, never deleted |

Calls that select an `operation` report missing operands by field name. Phases enter through `plan_replace_draft`'s phased form. Review mode gets
`plan_findings` only. Plans never hold open questions (ask with `question`
instead); a legacy canvas that still has some is cleared by the next
`plan_replace_draft`.

---

## Web tools

Both return `UntrustedContext` — fetched content is framed data the model
must not treat as instructions, and the frame is escape-proofed against
delimiter smuggling. Both respect sandbox network denial.

### `webfetch` (aliases `web_fetch`, `WebFetch`)
Fetch an http(s) URL as markdown (`url`, `max_chars` 1,000–100,000, default
30,000). HTML converts via html5ever-based markdown conversion; text/JSON/XML
pass through; binary is refused; ≤5 redirects with each new domain re-checked.
Fetching a fresh domain is **High** risk: `balanced` and below prompt per
domain (allow once / session / project / deny / never); domain rules live in their own
permission namespace. SSRF protection validates resolved addresses are public.
Each site's `robots.txt` is read once per session and honored for the
`bonsai` user-agent (falling back to `*`): a disallowed path is skipped with a
clear message. A missing or unreadable `robots.txt` allows the fetch.

### `websearch` (aliases `web_search`, `WebSearch`)
Search via Brave, Tavily, or SearXNG (`query` ≤400 chars and ≤50 words,
`count` 1–10, `include_domains` ≤8). Use `freshness` for an age filter
(`any`, `day`, `week`, `month` or `year`) and `provider` to override the
configured default. Returns bounded titles, URLs, dates and snippets. Search
never implicitly fetches result pages — the search-provider domain and each
source domain get separate network permission checks. Provider selection:
Brave → Tavily → SearXNG, or `BONSAI_WEB_SEARCH_PROVIDER` explicitly. See
[Language intelligence](language-intelligence.md#web-research) for
configuration.

---

## MCP tools (dynamic)

Each connected [MCP server](mcp.md) tool registers as
`mcp__<server>__<tool>` on the wire (dotted `mcp.<server>.<tool>` in
permission rules and hooks). MCP tools are `SelfAuthorized`; their risk tier
and batching come from the server's *user-declared* capabilities (undeclared
⇒ High risk + serialized). A remembered approval is bound to the server's
display id, capabilities, and the tool's full input schema — any change
re-prompts. Results are **always** untrusted-framed, even errors. A wire-name
collision with a built-in visibly degrades that server rather than shadowing.

---

## Batching quick reference

| Class | Tools |
| --- | --- |
| `ReadPath` | read, read_region, read_symbol, read_docs, glob, grep, symbol_search; read-only `agent` delegations |
| `WritePath` | write, edit (→ `GlobalWrite` in yolo or without a resolvable path) |
| `GlobalWrite` | discover_tools, apply_patch, bash (default), terminal, todowrite, set_session_title, tasks, peers, question, memory_write, recall, start_new_plan, goal_complete, all `plan_*`, write-capable/unresolvable `agent`, unparseable/unknown calls, blocking-hook-matched tools |
| `ParallelBash` | bash with `parallel:true` or `run_in_background:true` |
| `Independent` | project_info, git, skill, webfetch, websearch |

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Tool trait, output types, untrusted framing | `src/tool/mod.rs` |
| One file per tool | `src/tool/<name>.rs` |
| Registry profiles & registration | `src/tool/profile.rs`, `src/bootstrap.rs` |
| Batching classification | `src/agent/batching.rs` |
| Mutation guard | `src/tool/file_mutation.rs`, `src/tool/read_tracker.rs`, `src/tool/read_evidence.rs` |
| Action plans & authorization | `src/tool/action_policy.rs`, `src/tool/risk.rs` |
| Schema/search/output helpers | `src/tool/schema.rs`, `src/tool/search.rs`, `src/tool/output.rs` |
