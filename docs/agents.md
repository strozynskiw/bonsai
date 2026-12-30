# Agents and modes

bonsai distinguishes **agents** (user-facing personas in the main
conversation) from **subagents** (scoped delegations that return only a
conclusion). Both can be extended with markdown definitions — no source
changes.

## Agent modes

An agent mode picks the persona, tool registry, and view:

- **Agent / coding** *(default)* — the full coding tool set: read, edit,
  write, shell, background tasks, interactive PTYs, todos, delegation, and
  project inspection. Shows the TODO sidebar. This is the only persona that
  runs the [self-review pass](#self-review).
- **Plan** — read-only research plus the live **plan canvas** (the 16
  `plan_*` tools). Switch with `Shift+Tab` or press `1`/`2` outside the composer. The
  conversation stays in place, and a mode transition note tells the model
  the persona changed. `/start` (or `Alt+I`) hands the plan to the coding
  agent. [`/batch`](#split-a-goal-with-batch) drafts a plan that several
  agents carry out at once. Plan-canvas state persists (`/save`, `/plans`, `/export <path>`,
  `/discard`, `/new-plan`).
- **Review** — launched with `/review`; reviews uncommitted changes, the
  last commit, or the current branch versus `main`/`master` with enforced
  read-only tools. `/security-review` runs the stricter security-only audit
  of uncommitted changes through the same read-only registry.
- **Pull request review** — `bonsai review --pr <number>` in a shell reviews a
  GitHub pull request, checks every finding against the code and posts only
  after you confirm. See [Review a pull request](sessions.md#review-a-pull-request).
- **External review** — after [setting up Goose](external-review.md#review-with-goose),
  use `/review external goose --scope staged` to preview a patch. Repeat with
  `--approve CODE` to start a separate offline ACP session. The report stays
  outside the coding agent's conversation.

The coding and plan modes each keep their **own model selection** — `/model`
applies to the active mode, and a mode switch brings its model with it (see
[per-mode models](models.md#per-mode-models)). Review follows whatever model
is current.

Custom agents with `surface: [mode]` join the `Shift+Tab` persona cycle and
run on their definition's `model:` when one is set (else the current
session model). `effort`/`fallback_model` apply when the same definition is
invoked as a subagent; as a persona, reasoning follows the session's
remembered setting for the target model.

## Subagents

A subagent runs a focused sub-task in its **own fresh conversation** with
its own prompt and tool registry, then returns **only its conclusion** to
the parent — internal turns never enter the main context, so delegations
like "map how X works" keep the parent lean. The parent's model sees a
byte-stable **Subagents index** in its prompt and delegates through the
`agent` tool on its own; you can also nudge it ("use the explore subagent to
find where sessions are persisted").

Built-ins (read-only, reserved ids):

| Subagent | Purpose | Budget |
| --- | --- | --- |
| `explore` | breadth-first codebase orientation; returns `file:line` conclusions | 12 turns / 450 s |
| `review` | read-only review of current uncommitted changes | 12 turns / 450 s |
| `research` | depth-first investigation and synthesis | 36 turns / 900 s |
| `security-review` | read-only audit of effects, auth/untrusted-data boundaries, dependencies | 12 turns / 450 s |

Mechanics:

- **Concurrency** — `/settings` → `parallel agents` lets 1–5 independent
  read-only delegations run together in the foreground (default 5).
  They split the remaining [session token and cost limits](sessions.md#budgets).
  With both spending limits off, `run_in_background: true` detaches a
  read-only delegation (`sub-N` in `/tasks`). The parent parks and wakes on
  completion in the TUI and server. Headless runs the delegation synchronously
  when background mode is requested and reports that fallback.
- **Batches** — one `agent` call can declare up to 16 related tasks when some
  need another's answer or write at the same time: two inspections run
  together, then a third task compares them. Every task has an id, an agent
  and a prompt. It can also list the tasks it waits for (`after`), what the
  answer must contain (`expect`), a smaller set of the agent's tools, the
  files it may write (`paths`), and its own limits for turns, seconds, tokens
  and cost. Those limits only narrow what the agent and the session already
  allow.
  - Bonsai checks the whole batch first. A duplicate id, an unknown
    prerequisite, a cycle or an unavailable tool stops it before anything
    starts.
  - A task that writes works in [a worktree of its own](#tasks-that-write).
  - Tasks start once their prerequisites succeed, up to the
    `parallel agents` setting. With several slots and no shared token or cost
    limit, Bonsai starts the longest chains first. Ties follow plan order.
    With a spending limit, ready tasks start in plan order and share the
    remaining budget. Unused shares go to the tasks still waiting.
  - Answers reach the next task as data, shortened to 40,000 characters in
    total.
  - When a task fails, only the tasks behind it are skipped. Stopping the
    call stops everything in it, and finished answers are kept.
  - The result lists every task once, in the declared order, as succeeded,
    failed, cancelled or skipped.
  - Batches run in the foreground.
- **Shared checkout** — `agent` and its alias `task` can run together only
  when Bonsai resolves both targets and confirms their tools are read-only.
  A parent write or a write-capable delegation waits for all earlier
  readers in the session, including detached readers. An unknown agent
  fails before launch. If a custom agent lists an unavailable tool, Bonsai
  skips that grant and runs the agent alone in the foreground. It rejects
  requests to detach such an agent.
- **Changing direction** — an explicit replacement such as “Scratch that.
  Summarize what you found.” interrupts unfinished foreground read-only
  subagents and skips later calls from the old turn. Completed results and
  reported usage stay in the session. A follow-up such as “Also check the
  tests” waits for the current group to finish. Pausing, clearing, or
  replacing a goal stops foreground research for that goal, even if you
  immediately resume it. Detached subagents follow the existing
  [foreground and whole-run controls](tui.md#keybindings).
- **Bounded** — built-ins use fixed compiled budgets; custom subagents
  default to 75 turns (cap 500 via `max_turns`) / 30 min. On exhaustion the
  subagent normally gets one final turn without tools. Its token usage
  counts toward the session totals shown in `/ctx`.
- **Saving progress** — in a saved session, a foreground worker waits
  for the parent to save the response before running its next tool.
  If that save fails or the reply is lost, the worker stops. A timeout
  during the wait also skips the final model call. Check available
  storage and inspect `bonsai recovery list` before retrying. Earlier
  edits may still exist in a worker's checkout.
- **Isolated** — fresh conversation, own read tracker; its file reads don't
  disturb the parent's read-before-write state. Delegated read evidence and
  workspace effects return with the conclusion for attribution.
- **No recursion** — a subagent cannot spawn subagents.
- **Safe by default** — built-ins and custom definitions without `tools:`
  are read-only over *files*. Subagents receive project steering in trusted
  workspaces and see the skills index when their tool grants let them load
  the listed skills. Mutating grants pass through the parent's permission
  gates and serialize against conflicting work. A custom subagent needs an
  explicit [MCP](mcp.md) tool grant, and calls still go through extension
  approval.
- **`/subagents`** (alias `/subtasks`, or `Alt+S`) — live view of running
  and finished subagents: prompt, status, elapsed, live tool calls, final
  result; `m` sets a session-scoped model override for an agent name.
- **`/agents`** — the combined manager. Every row is tagged `agent`,
  `subagent`, or `both`, plus `built-in`/`project`/`global` origin. Editing
  a built-in changes only its enabled state and model assignments (stored in
  SQLite); its compiled prompt, tools, and limits stay built in.

### Tasks that write

Subagents that write can work at the same time when one `agent` call declares
them as tasks. Each gets its own [recovery worktree](recovery.md), created from
one snapshot of your project, uncommitted changes included. A task that builds
on others starts from their results instead, and so does a read-only task that
reviews them. Nobody sees or overwrites another task's edits, and your project
stays as it is.

- **Same limits.** A worktree changes where a subagent works, not what it may
  do: permissions, sandbox, hooks and budgets are the session's. With the
  sandbox on, its commands can write to that worktree but not to your project.
  MCP tools cannot be tied to a worktree, so a task that writes can't have any.
- **Project instructions.** Each worker reads the rules in its working copy
  and inherits any parent rules from the source project. Moving a worktree
  under a different storage directory does not add that directory's rules.
  Tasks in another trusted project use that project's rules.
- **`paths`** narrows a task to some files, as globs such as `src/import/**`.
  File tools refuse anything else. A task whose commands changed another of
  the project's files counts as failed, and its files are kept. New files that
  commands leave behind, such as caches, are only listed.
  In a Cargo workspace, declaring files for one writer means every writer
  in that repository needs its own file list. The [package
  boundaries](#partial-cargo-verification) apply even to tasks whose
  results stay separate. Ordinary delegation without file lists keeps
  the full checkout.
- **Databases, ports and setup** come from
  [`[worktree]`](configuration.md#worktrees-of-subagents) in the project's
  settings.
- **Results** are listed for each task: its recovery id, the commit it started
  from, changed files and the checks it ran. The report also says which results
  conflict. Nothing is applied until you do it, in the order given:

  ```sh
  bonsai recovery inspect <id>
  bonsai recovery merge <id>
  ```

- **Interrupted work is kept.** When a task fails, you stop the call or Bonsai
  itself ends, what the task had written stays available under its recovery id.
  Continuing the session lists the results still waiting.

This needs a trusted Git repository without unresolved conflicts and a saved
session. If a worktree can't be created, no task of the batch starts. A single
writing task outside a batch works in your project as before.

### Tasks in another repository

When a change needs a second repository too, such as an API and the page that
calls it, [open its folder](tools.md#folders-outside-the-project) with
`/add-dir ../api` and ask for both. The agent gives that part to a subagent with
the task field `folder`. The subagent works in a worktree of that repository, and
`bonsai recovery merge <id>` applies its result there. You can run the command
from anywhere.

- **You trust each repository by itself.** Start `bonsai` there once and choose to
  trust it. Until then no task can work in it.
- **Its own rules apply there.** The task follows that repository's `AGENTS.md`,
  `.bonsai` settings, skills, hooks, saved approvals, writable folders and
  network limit. Your autonomy level and the sandbox switch are the session's.
- **It can read your project, not change it.** Tasks in your project that wait
  for it get its answer, not its files.

For a plan across repositories, try `/batch Rename price in ../api and in the page`.
Check the **Repository** line and the files under each task before typing `go`.
A task without a repository belongs to the current project. Its `files` are
relative to that repository. Opening a folder and trusting it are still separate
steps. A closed or untrusted target stops the batch before any agent starts.

Each writer recalls its own project's notes. Rust diagnostics use a separate
language server inside the worktree sandbox when available. In a plan across
repositories, each writer receives its task, your request and answers from
prerequisites. Other tasks and plan sections stay out of its prompt. The
writer's file tools have no extra open folders.
The command sandbox limits writes and networking. Shell commands can still
read outside the worktree, so review their scope.

A plan that targets another repository leaves each change for review separately.
Run `bonsai recovery inspect <id>`, then `bonsai recovery merge <id>` for
the changes you want, in dependency order. Review the checks for each change.
There is no combined check or single commit across repositories.

### Split a goal with `/batch`

`/batch` is experimental. Use one agent for small tasks. In
[three paired GPT Terra runs](../eval/evidence/terra.md#four-independent-decoders),
four parallel tasks took a median of 104 seconds against 70 for one agent.
Both passed all 17 hidden tests. The parallel plan used about four times as
many uncached input tokens.

`/batch <goal>` asks the plan agent to look into the goal and draft it as
separate tasks, each with an id, its files and the tasks it waits for. Nothing
runs until you have read the plan. Change it like any other plan, then start it
with `go`, or with `/start` and **In parallel**. `/batch` alone starts the plan
you already have. In the browser, use **Split for agents** and **Run in
parallel** in the plan. On a phone, open **⋯** for **Run in parallel**,
**Save**, **Saved plans** and **Export**. Use **Document** to switch to
**Board** or **Graph**. The comment icon beside a heading lets you ask
for a revision before you start work.

If **Save** reports “Not saved”, review the draft and choose **Save**
again when ready. If it says “Save unconfirmed”, open **Saved plans**
to check which revision reached the library. A connection error can
arrive after the save. Bonsai never repeats the write automatically.

For an initial split with clear, separate files, the planner can hand the
draft directly to Bonsai for review without another model request. This
works for a flat list or a single phase. With several phases, each task
after the first phase must explicitly list every task in the preceding
phase as a dependency for this shortcut. Implicit or partial dependencies,
unresolved questions, overlapping paths or a failed planning step keep
the planner involved. Review the scope and dependencies before starting.

If two splits have similar workloads, look for tests that can run
together in one checkout. For example, two independent implementations
might each have parser and report tests. A single worker can check both
Python components with `python3 -m unittest test_parse test_report`.
This can reduce repeated checks when the changes come together.
Keep real dependencies and package boundaries intact. Agree on an
example input and expected output if the implementations must match.

The planner and built-in writers can use `read_files` to inspect two to
eight named text files in one turn. For up to four files it requests the
first 100 lines of each. For five to eight files it skips files over 12 KiB
and previews 50 lines per file. Put the shared requirements first. The
planner and batch writers can read up to 200 lines of that first file in
a group of five, 150 in a group of six, or 100 in a group of seven. A
group of eight gets 50 lines each. The total stays within 400 lines.
Bonsai checks permissions and records coverage separately for each file.
A missing or denied file stays visible in the result. A writer can follow
up with `read` or `read_region` for more detail. Reading the start of a
long file does not authorize replacing it. Each writer must read the files
it wants to edit in its own checkout.

- **One agent per task.** Each reads your request and its own assignment.
  In a single project without package scopes, agents also get the shared
  plan sections, open questions, unresolved findings and their phase name.
  In this case, put common requirements in a shared section.
  Each works in [a worktree of its own](#tasks-that-write) and can write
  only the files its task names, plus the lock files that go with them.
  A plan needs 2–16 open tasks, each with an ID. A task with no explicit
  dependencies waits for the previous phase that still has open tasks.
  If that creates a cycle, Bonsai keeps the plan open for editing. For
  example, if parsing needs a report from a later phase, move the report
  before parsing or put both tasks in one phase and keep the dependency.
- **Cargo package worktrees.** List the files of every task. For a change
  affecting part of a workspace, a writer gets those packages, their users,
  dependencies needed to build them and shared workspace inputs. It can use
  file tools on this checkout. Shell and Git tools stay unavailable because
  they can reach files outside it. Each repository keeps its own trust,
  memories and permission rules. Explicitly name shared files such as the
  workspace lockfile when needed. These can affect every package. A wildcard
  such as `crates/api/**` must identify a package first. For package or
  multi-repository plans put each required contract in the task itself.
  Its writer receives that task, your request and the answers to its
  prerequisites, without other generated plan sections.
- **One result for a single project.** [Plans across repositories](#tasks-in-another-repository)
  keep the results separate. In a single project, Bonsai puts them together
  in dependency order in one more worktree. After each one, it repeats the checks that
  passed for the tasks so far. The final [checks](configuration.md#verification)
  cover the project unless the combined checkout covers only some packages.
  If those checks fail, the reply leads with the failure even when every
  task succeeded. Expand the agent tool for file totals, the baseline and
  the recovery command. Review the diff before applying the changes.
- **Check results need evidence.** For example, the last command in
  `go test ./a; go test ./b` can succeed after the first one fails.
  Bonsai leaves that inferred sequence unverified. Even with `&&`, two
  `unittest` or two `node --test` runs can leave a shared summary that
  Bonsai cannot attribute to either command. Group compatible targets
  in one invocation, such as `python3 -B -m unittest tests.test_parse tests.test_report`
  or `node --test tests/parse.test.mjs tests/report.test.mjs`.
  Otherwise run each check in a separate shell call. Repeated worker
  checks and the project's final checks need fresh results on the combined
  files. A successful `unittest` exit with zero tests still leaves verification
  incomplete, even for a configured command.
- **Checks that rewrite files.** If a check rewrites a source file in the
  combined worktree, Bonsai restores the file before the next check. A
  successful exit on the temporary version leaves the restored files
  unverified. If this happens while adding a task, its changes stay
  separate for review. Configure check-only mode for formatters and
  put generated output in an ignored directory.
- **Task checks** run inside each worker’s checkout. A worker can finish
  while a test still needs code from a sibling. In that case the reply
  can say “2 tasks finished. Task checks · 1 failed.” A passing **Combined**
  count covers checks run on the assembled files. Task checks that failed,
  were blocked or went out of date remain visible. An **unconfirmed**
  check ran but gave no clear result.
  For example, two test runs can share one summary. Bonsai counts these
  checks without replaying them. Expand the agent tool to find the task
  and run its checks separately. “No combined checks recorded” leaves
  integration unverified.
- **File approvals.** If several workers are waiting, check the task
  name above the diff to see which worker proposed the change. Review
  the exact targets and effects. The name identifies the requester and
  does not limit a saved rule to that worker.
- **Repeated approvals.** A command that passed on two tasks can fail
  when a third joins them. For example, `batch merge · 3 tasks · check 2/3`
  is the second of three scheduled checks on files from three tasks.
  Each merge, repair and final suite has its own count. Final package
  checks have their own label. Each one-time approval covers one run.
- **If you deny a combined check**, Bonsai leaves the result that needed
  the check separate for review. It does not send the worker back for a
  repair or ask again for that command in the same directory during the
  combination. A blocked final check leaves the combined work available
  for review without marking verification successful.
- **Ignored setup files stay local.** Before installing a worker’s changes,
  Bonsai checks for ignored files in the combined checkout. If the change
  would overwrite one or remove its ignore rule, the result stays separate
  for review. This includes changes that would turn an ignored file into a
  directory or replace an ignored directory with a file.
- **What doesn't fit goes back.** When a result conflicts with the others or
  breaks a check, the agent that wrote it gets two attempts to fix that.
  A repair needing wider package access stays separate for review.
  Otherwise the result is left out, together with everything that builds on it,
  and waits under its own recovery id. New files outside a task's own, such as
  caches that a check wrote, are not part of the combined result. The report
  names them.
- **You apply it.** Your project stays as it is. `/finish` shows the combined
  change, [settles conflicts](recovery.md#resolve-conflicts) with your own edits
  and commits it. In the browser, the same is in Review. Bonsai checks off the
  tasks in the combined result. A successful task that needed no edits also
  counts once all its prerequisites are done.
- **Each change stays readable.** `bonsai recovery list` names tasks with changes, and
  `inspect` and `diff` show its own report and changes until you commit, merge
  or discard the combined result. Discarding it discards its tasks' results too.
  The plan still shows those tasks as done. Open them again to rerun them.

#### Partial Cargo verification

Bonsai reads workspace manifests to resolve the package graph before making
a worktree. A partial checkout keeps unrelated sources out of the working
files. The Git repository still contains its history. Trusted project code
such as build scripts follows the command sandbox and can read beyond the
checkout.

For a partial combined checkout, Bonsai narrows a plain Cargo test profile
to affected packages, including reverse dependencies. It keeps compatible
flags such as `--locked` and uses a private target directory. The report
calls this **Partial verification**. If Cargo reports zero executed tests
across all targets, the check stays inconclusive. Empty doc tests do not
cancel a passing test in another target. A custom command that cannot
be narrowed stays unrun. Explicit member lists can make Cargo require a manifest outside
the checkout. Bonsai reports that failure and leaves the change for review.
It never expands the checkout or rewrites the manifest to make tests pass.
If a check changes a source file, Bonsai restores the proposed change
and marks the check as stale. A newly generated Cargo.lock is discarded.
Changes to an existing lockfile also invalidate the check. Separate results,
including those from different repositories, report package checks as
pending. For a plan spanning multiple repositories, a file-only worker
gets its own repository's targeted test command when Bonsai can narrow
it. The command is a reference for the report. The worker cannot run
shell commands or Git. A custom test profile stays with its repository.
Run the full suite separately before shipping.

Bonsai stops before starting package worktrees for an unreadable workspace,
a package nested in another selected package, a selected root package,
a custom target outside its package, or a worktree setup command that could
run across the repository. Split the plan or handle that change separately.

## Defining your own

Drop a markdown file with YAML frontmatter into an `agents/` directory
(standard [resource precedence](configuration.md#resource-directories):
`.bonsai/agents/` > `.claude/agents/` > `.agents/agents/` >
`$BONSAI_HOME/agents/`; project files need workspace trust; built-in ids are
reserved):

Required string fields reject YAML null values (`null`, `~`, or an empty value).
Quote `"null"` or `""` when that literal text is intended.

```markdown
---
name: api-explorer
description: Maps HTTP routes and handlers, returns file:line
tools: [read, grep, symbol_search]
surface: [subagent]          # [mode] for Shift+Tab, or [mode, subagent] for both
# model: f                   # a shortcut letter, or codex:openai/gpt-5.5
# effort: low
# fallback_model: anthropic:anthropic/claude-sonnet-4-6
# fallback_effort: medium
---
You are a read-only API exploration subagent. Locate route/handler definitions
with grep and symbol_search and report them as `file:line` with method + path.
Do not modify anything.
```

| Field | Required | Meaning |
| --- | --- | --- |
| `name` | yes | definition id; match the filename; built-in ids reserved |
| `description` | yes | one line for `/agents` and the model's Subagents index |
| `surface` | no | `[subagent]` (default), `[mode]`, or `[mode, subagent]` |
| `tools` | no | Grant scope. Omit for the shared read-only default. Additional grants include `write`, `edit`, `bash`, `terminal`, and discovered MCP tools by wire name (`mcp__github__create_issue`) or dotted id (`mcp.github.create_issue`). Unknown names are reported by `/agents`. |
| `model` | no | model selector — a shortcut letter (follows the live binding) or a full `/model` selector. Applies on both surfaces: as a subagent and as a `Shift+Tab` persona. Omit to inherit the parent/session model. |
| `effort` | no | reasoning-effort override for subagent invocations (persona runs follow the session's remembered reasoning) |
| `fallback_model` / `fallback_effort` | no | backup used when the primary is unavailable or fails after normal retries (subagent invocations) |
| `enabled` | no | default true; disabled definitions stay visible but can't run |
| `view` / `color` | no | presentation for a mode-surface agent |
| `max_turns` | no | custom-subagent turn cap (1–500) |
| `permission` | unsupported | recognized for compatibility but rejected until agent-scoped permission profiles are enforced |

Without `tools:`, personas and subagents share the built-in grants
`project_info`, `read`, `glob`, `grep`, `symbol_search`, `git`,
`read_region`, `read_symbol`, `skill`, and `question`. Subagents get
`skill` when the active skills index has entries. An explicit `tools:`
list scopes a subagent to the named grants. A scoped persona also keeps
`skill` and delegation when registered. Personas using the default scope
also retain discovered MCP tools, and canvas personas receive their plan tools.

Model resolution order: a live `/subagents` override (session-scoped) →
`model` → `fallback_model` → the parent model. Provider failover is sticky
for the rest of one delegated run and applies only to provider errors —
never to cancellation, permission or tool failures, timeouts, or budget
exhaustion. Built-in read-only lanes cap reasoning effort at `medium`
(downshift only).

`/agents new` opens a composer wizard (details → tools → prompt → review,
with `Ctrl+G` prompt generation); `/agents init` writes an example file.

## What else a change may affect

A diff doesn't show what breaks elsewhere. Every review, from `/review` to the
self-review and `bonsai review --pr`, starts with a short list of places to
check, and says why each one is on it:

- **Items that are gone or look different** to their users, with the files that
  still mention them. Items that only moved or gained something are left out.
  Works for Rust, TypeScript, JavaScript, Python and Go.
- **The public API of a library** that lost or changed something, even when
  nothing in the repository uses it. This covers Cargo and npm packages that are
  not marked as private.
- **Packages** of a Cargo workspace that use a changed one.
- **Files that need more care than their size suggests:** migrations, API and
  data formats such as OpenAPI or Protobuf, lock files, and files that a program
  generates.
- **Files that usually change along,** but didn't: documentation, a test or a
  style sheet that was part of at least 70% of the latest commits to a changed
  file.

Bonsai finds these in your code and Git history without a model, usually in
under two seconds. They are hints. A reviewer reports only what it can confirm.

## Self-review

Before the coding agent reports a task done, it can run a **self-review
pass**: the uncommitted diff (scoped to changes this run actually made —
peer-session edits are subtracted) is handed to a fresh read-only reviewer
subagent, and the critique comes back as harness evidence — "a reviewer
examined your changes; fix anything genuinely wrong, then confirm." If
something is wrong the agent fixes it in place; otherwise it confirms and
stops. At most once per user message; skipped when nothing changed or the
diff is trivial.

`/self-review auto | on | ask | off | status`:

| Mode | Runs |
| --- | --- |
| `auto` *(default)* | off — the pass costs turns without measured gains; opt in with `on` |
| `on` | always |
| `ask` | prompts each time (skipped when noninteractive) |
| `off` | never |

Set a startup default with `BONSAI_SELF_REVIEW=auto|on|ask|off`. Reviewer
disposition (fixed / none-needed / rebutted) and finding counts are recorded
and surfaced in the [completion report](headless.md#the-completion-report).

**Reviewer model.** By default the reviewer runs on the parent model. Pin a
different one — cheaper, or independent for less correlated blind spots — with
`/self-review model`, which opens the model picker; `/self-review model default`
clears it. The choice persists under the `self-review` built-in-subagent
settings id (the same store as `/subagents` assignments), so it survives a
restart. Self-review is **not** a delegatable subagent — it never appears in the
`/subagents` picker and the model can't call it — which is why its model lives
under `/self-review`, next to its mode toggle.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Personas & prompts | `src/agent/persona.rs`, `src/agent/prompts.rs` |
| Subagent registry & live view | `src/subagent/` |
| Delegation tool, catalog, runner | `src/tool/agent/` |
| Custom definitions | `src/resource/agent.rs` (discovery: `src/resource/discovery.rs`) |
| What else a change may affect | `src/review/reach.rs` |
| Self-review | `src/self_review.rs`, `src/agent/self_review.rs` |
