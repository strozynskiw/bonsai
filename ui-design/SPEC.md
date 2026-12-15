# bonsai web UI — specification

Status: **in progress.** See [BACKLOG.md](BACKLOG.md) for completed and
remaining work. Tracking issue: #237 (web UI and the
"one UI, many agents" direction). Related: #45 (protocol v1), #47 (next
client), #238 / #9 (rewind, forks), #240 (warm startup), #249 (long-session
memory).

This document is the reference for building the bonsai graphical interface.
It defines the architecture the UI depends on, every view, what each view
contains, which engine data drives it, how it behaves, and what is still
missing in the engine or protocol. Mockups live in [`mockups/`](mockups/);
each view below names the mockup it follows.

Requirement keywords: **must** is required for the phase that introduces the
view; **should** is expected unless a reason is recorded; **may** is
optional.

---

## 1. Goals and non-goals

### Goals

1. **One UI, many agents.** Start one interface and supervise several
   concurrent agents across several projects.
2. **Supervision and review, not TUI parity.** The TUI stays the primary
   surface for driving a single agent. The UI is best at:
   - seeing many agents at once;
   - answering approvals quickly, from desktop or phone;
   - reviewing a whole change set;
   - turning review comments into agent work;
   - shaping plans.
3. **Fast and local.** Loopback-first, a small embedded asset bundle, and no
   build step in `cargo build`.
4. **Same engine, same guarantees.** Every action goes through the engine's
   normal paths for permissions, sandboxing, budgets, persistence and
   completion. The UI never holds authority the TUI does not have.

### Non-goals

- Multi-user, accounts, remote hosting or a hosted service.
- An "approve all" control of any kind.
- A second agent engine, or linking the engine into another process.
- Native toolkits (iced, egui) and Electron.

---

## 2. Architecture the UI depends on

### 2.1 Components

```
browser / Tauri shell ──HTTP + SSE──▶ bonsai hub (one per user, loopback)
                                          │ project registry, agent supervisor,
                                          │ event fan-in, approvals inbox,
                                          │ global budget, concurrency cap
                                          ├─stdio─▶ bonsai worker (agent A)
                                          ├─stdio─▶ bonsai worker (agent B)
                                          └─stdio─▶ bonsai worker (agent C)
```

**`bonsai worker`** is one agent in one process:
- It runs the existing engine (`RuntimeBuilder`, the server controller,
  workspace trust, sandbox, budgets, storage), driven over stdio.
- It speaks the server contract (`docs/server.md`) framed as JSON lines.
  There is no new protocol: `src/server/contract.rs` and
  `docs/server-contract.json` keep covering it.
- One agent per process is required because write scope and other state are
  process-global (`src/tool/write_scope.rs`).

**`bonsai hub`** is a router and supervisor, never an engine. It:
- serves the UI assets and the HTTP/SSE API;
- spawns and reaps workers;
- merges worker events into one stream per UI client;
- routes commands and interaction answers to the owning worker;
- enforces the hub-level budget and concurrency cap.

**Single-workspace mode.** The existing `bonsai serve` keeps working
unchanged. The UI should also run against a plain `serve` with reduced
features: one project and one running session.

**Tauri shell (optional, late).** It starts the hub and adds a tray icon,
native notifications and a global hotkey. Its Rust side launches the
`bonsai` binary and never links the engine.

### 2.2 Invariants

- **Answers are bound.** An interaction answer is bound to its session, run
  and prompt, and is consumed once by the owning worker. A stale,
  wrong-run or wrong-type answer cannot grant authority.
- **Autonomy is capped.** The UI can never raise autonomy above the level
  the operator saved in the TUI. This is the same cap ACP enforces.
- **Disconnecting changes nothing.** A disconnected UI client never cancels
  work and never approves prompts.
- **Content from tools is untrusted data.** Tool output, file content, web
  content and model text are rendered as text, never as HTML, and never
  executed (see §8.3).
- **Concurrency in one repository uses peer sessions.** The write lease and
  fencing already make several processes per project root safe. By default
  a new parallel agent gets its own recovery worktree.

### 2.3 Product decisions still open

| # | Decision | Default until decided |
| --- | --- | --- |
| D1 | `docs/overview.md` promises "no daemon"; the hub is opt-in | Hub is opt-in (`bonsai hub`); TUI, headless and `serve` unchanged |
| D2 | Can workspace trust be granted from the UI? | No; trust stays TUI-only and the UI shows how to grant it |
| D3 | Hub command name | `bonsai hub` |
| D4 | First stable client for protocol v1 | Web UI + Zed/ACP as the two clients (#45) |

---

## 3. Information architecture

```
Mission control (home)
 ├── Agent console        (one per agent/session)
 │    ├── Review           (change set of a run, inline comments → agents)
 │    └── Plan canvas      (plan mode for that session)
 ├── New agent dialog
 └── Hub settings         (projects, budgets, concurrency)

Phone: Mission control (list) → Agent console (compact) → approval
```

- **Mission control is the start screen** and the agent picker.
- **Consoles share one shell:** project-tree sidebar, top bar and command
  palette.
- **Every view has a stable URL** so it can be bookmarked and notifications
  can deep-link to it:
  - `/` for Mission control;
  - `/p/<project>/s/<session>` for an agent console;
  - `…/review/<run>` for review;
  - `…/plan` for the plan canvas.

---

## 4. Global elements

### 4.1 Top bar

Present on every view except the phone layout. Contents, left to right:

1. **Product mark**, which links to Mission control.
2. **Context:**
   - in a console: project name, git branch, and "worktree <id>" when
     isolated;
   - in Mission control: workspace filter chips.
3. **Model selector:** `connection · model`. It opens a list of authorized
   connections and their models, the same as TUI `/model` and the ACP
   selector. Changing the model is refused while a run is active, with an
   explanation.
4. **Autonomy selector:** applies to the selected agent, independently of
   other agents, from `ask` up to the operator cap. Higher levels are not
   shown. The New agent form defaults to `ask`; its choice survives queueing
   and reloads.
5. **Session usage** (console only): tokens and cost. Cost reads `unknown`
   when pricing is unknown, never `$0`.

### 4.2 Project-tree sidebar

Mockups: `a2-console-calm`, `a-console`.

**Header row:**
- "← All sessions", which goes to Mission control;
- "Filter sessions" input, which filters by session title and project name;
- "+" button, which starts a new agent in the current project (see §5.6).

**Project rows:**
- Chevron, project name, and a session count when collapsed. The full path
  appears in the tooltip.
- Collapsed and expanded state is remembered per user.
- The current project is first. Other projects are ordered by most recent
  activity.

**Session rows:**
- Desktop peer rows show Needs you, Running or Queued beside their titles.
  Project groups and picker options identify Open and Saved projects, with
  Opening… while a project starts. Cached saved history has no live status.
- One line, 28 px: status dot, title (ellipsis when long) and a
  right-aligned meta field.
- **Status dot:**
  - amber means it needs you (a pending interaction);
  - green means a run is active;
  - no dot means idle, paused or done.
  - Colour is never the only signal: the meta text names the state.
- **Meta field:**
  - "N approval" or "question" when something is pending (amber);
  - elapsed time when running;
  - "paused", "blocked" or "budget" for those goal states;
  - otherwise the relative time of last activity.
- The active session row has a subtle background. There is no border and no
  card.
- A peer session owned by the TUI shows "TUI" in the meta field and opens
  read-only.

**Overflow:** each project shows ten recent sessions on desktop and three in
the browser, plus active or drafted sessions, then "Show N older".

**Data:**
- Optional All / Needs you / Running controls filter the local tree and desktop
  peers using one shared predicate. Waiting requests take precedence over running
  work; queued/idle work remains in All. Search, counts and keyboard stepping use
  that same scoped result set. Saved and still-opening projects are excluded from
  live scopes. The picker remains complete, and filtering leaves sessions, drafts,
  project lifecycle and permission handling untouched.
- the session list per project, from the SQLite `projects` and `sessions`
  tables, through the hub;
- per-session metadata: title, goal state, pending-interaction count, cost
  and last activity (see gap G3).

### 4.3 Command palette (⌘K / Ctrl+K)

Mockup: `b-focus`.

- **One input with a filtered list.** The selected row is marked with a
  leading `>` and no background highlight, following the project's picker
  rule. Details sit in a separate right-aligned column.
- **Commands:**
  - switch model or mode (coding, plan, review);
  - change autonomy (capped);
  - go to a session or project;
  - new agent;
  - open review or plan;
  - pause, resume or clear the goal;
  - stop the run.
- Typing `/` in the composer offers the same commands that make sense
  there.

### 4.4 Approvals and notifications

- **Badge.** A count of pending interactions across all agents shows in the
  sidebar header and the browser tab title, e.g. `(2) bonsai`.
- **Web Notifications** (opt-in) fire when a run needs approval, asks a
  question, finishes or fails. They deep-link to the prompt. Tauri uses
  native notifications.
- **Nothing is approved from a notification.** Clicking it opens the
  prompt.

### 4.5 Keyboard

| Key | Action |
| --- | --- |
| ⌘K / Ctrl+K | Command palette |
| ⌘↵ / Ctrl+↵ | Send message |
| Esc | Close the palette or dialog; otherwise blur the composer (never stops a run) |
| ⌘. / Ctrl+. | Stop the active run (asks to confirm if a write is in flight) |
| g then m | Mission control |
| j / k | Next / previous session in the sidebar |
| [ / ] | Previous / next pending interaction across agents |

There are no single-key approve or deny shortcuts. Approval buttons must
have focus and be activated explicitly.

### 4.6 Connection state

- **Live:** no indicator.
- **Reconnecting:** a thin bar at the top reading "Reconnecting…". Controls
  that need the server are disabled.
- **Resync** (`reset` with `resync_required`): the view reloads the
  snapshot, keeps the scroll anchor, and shows "Updated from server" for
  2 seconds.
- **Hub unreachable:** a full-page state with a retry button and the
  command to start the hub.

---

## 5. Views

### 5.1 Mission control (home)

Mockup: `c-mission-control`.

**Purpose.** See every agent at once, start new work and answer what is
blocking.

**Layout:**
- **Top bar:** workspace filter chips (all projects, or one), today's usage
  (runs, tokens, cost), and a "+ New goal" button.
- **Left column, "Needs you":** the approvals inbox. When a successful
  refresh confirms it is empty, the board uses the full width.
- **Main area:** populated groups for Review next, Running, Paused · blocked
  and Done. Decisions appear once in the inbox. New agent is docked below
  the scrolling workspace.
- **New agent:** the editable form scrolls while Start or Queue stays visible
  below it. The model, workspace and approval choices remain visible in the
  settings summary when its fields are collapsed.

**Approvals inbox:**
- Shows every pending interaction across agents, oldest first.
- Each card shows:
  - the session and the prompt kind (permission, sandbox, question,
    web/extension/hook permission);
  - the age;
  - the command or question;
  - the advertised decisions as buttons.
- **Decision buttons by kind:**
  - permission: "Allow once" and "Deny", plus other decisions only if the
    prompt advertises them;
  - sandbox: allow once, allow for session, deny;
  - question: one button per choice, plus cancel.
- A footer line states that there is no approve-all and that each answer is
  bound to its run.
- The unfiltered board shows "Nothing needs you." once the inbox is
  confirmed empty. While waiting for prompt bodies, show "Checking for
  waiting prompts…". Failed reads offer Retry and keep prompts that
  loaded from other agents. Loading and errors stay visible on phones.
- A prompt card belongs to its session, run and request. Refreshes cannot
  restore an answered prompt or reuse a previous run's decision buttons.

**Board columns:**
- Cards come from goal state and run lifecycle:
  - **Running:** a live run or queued start without a pending interaction.
  - Pending interactions appear in the inbox instead of another board card.
  - **Review next:** a completed run with an unlanded worktree, awaiting inspection.
  - **Paused · blocked:** a stopped goal, a goal ready to start, or a run
    that failed, was interrupted, was blocked or ran out of budget.
  - **Done:** the remaining finished sessions.
- Run completion and verification are separate. Cards say Run finished,
  Checks passed, or No checks recorded from the corresponding evidence.
  Stale and failed verification remain explicit, including on stopped runs.
  An unmerged worktree invites inspection without claiming there is a patch
  or that merging is safe.
- Keyboard focus follows a card between populated groups. If it moves to the
  loaded inbox, focus lands on the request group rather than an approval action.
  Removed results and history controls return focus to agent filtering, or to
  Mission control when the filter is hidden.
- "Show older" includes finished runs from more than 24 hours ago and
  sessions with merged, kept or discarded worktrees. Paused goals and
  worktrees awaiting a decision stay visible. "Hide older" restores the
  recent view.
- "Filter agents" matches names, task descriptions and models, including
  older sessions. During a search, hide groups without matches. Escape
  clears the filter. The inbox and slot count always cover all agents.

**Card content:**
- title and elapsed goal time;
- goal objective (2 lines, then ellipsis);
- progress bar = completed todos / total todos (hidden when there are no
  todos);
- last activity line: the last tool, waiting reason, or terminal reason
  such as "budget-limited · $2.00 cap";
- model, and session cost.

**Card behaviour:**
- Clicking a card opens that agent's console.
- A card with a pending interaction has an accent border.
- Done cards show the verification status from the completion report
  ("verified", "partially verified", "not verified").

**"+ New goal"** opens the New agent dialog (§5.6).

**Hub limits are visible:**
- the global budget (when set), shown as `$spent of $cap`;
- the concurrency cap, shown as "3 of 4 agents running". When the cap is
  reached, new agents queue and the card shows "Queued".
- The server owns the FIFO start queue. Closing a tab preserves pending
  starts, and every tab shows the same queue. Each entry keeps its first
  message, optional goal, model, mode, isolation and approval limit.
- Held cards explain changed authorization/policy, a failed start or a server
  restart, with an explicit bounded start confirmation and Remove from queue.
  Restarted servers wait for confirmation; they never replay an admitted run.

**States:**
- No projects: explain how to trust a project in the TUI (D2), and offer
  the command.
- No sessions: show a "Start your first agent" call to action.

**Single-workspace mode:** the board shows one project, and at most one
card can be Running.

### 5.2 Agent console

Mockup: `a2-console-calm`. `a-console` is a denser earlier variant, kept
for reference.

**Purpose.** Work with one agent: read and steer the conversation, answer
prompts, and follow goal, todos, context and changes.

**Layout:** three columns: project-tree sidebar (§4.2), transcript,
context panel. Below 1100 px the context panel becomes a drawer; below
760 px the sidebar becomes a drawer too.

#### Transcript

- Single column, max width about 720 px, centred, with generous spacing.
- Requests have a small link-colored speaker label and a slim rule beside
  the text. Replies use the leaf and green bonsai label. Previous and Next
  move between requests, and Quote inserts selected reply text into the draft.

**Item types and their sources:**

| Item | Source events | Rendering |
| --- | --- | --- |
| User message | `user_message` | Plain text, preserving newlines |
| Assistant text | `assistant_delta`, `assistant_done` | Streaming markdown (sanitized, §8.3); only the streaming tail re-renders |
| Reasoning | `reasoning_delta` | Collapsed "Thinking" disclosure, muted; expanded while streaming only if the user opted in |
| Tool activity | `tool_started`, `tool_output`, `tool_result` | Consecutive read-only calls collapse into one line ("Read 2 files, searched 2 patterns ›") that expands into the list |
| Command | `tool_result.content.type == command` | Command line, exit code, duration; stdout/stderr collapsed after 20 lines with "show all"; truncation notice |
| Edit | `tool_result.content.type == edit` | File card with path, signed colored counts and Open diff. Consecutive successful edit previews fold into rows. An explicitly opened preview stays open across updates. |
| Context | `content.type == context` | Provenance label (file, web, MCP) plus collapsed content; untrusted origin is labelled |
| Background task | `content.type == background_task` | Row with task id, status, and "view output" |
| Subagent | `content.type == subagent` | Row with subagent id, task title and status; expands into its own compact transcript |
| Wait | `content.type == wait` | Muted row: "Waiting for …" |
| Interaction | `interaction`, `interaction_resolved` | Inline prompt card (below) |
| Status | `status` | Muted single line, replaced by the next status, never persisted as history |
| Error | `error` | Red-tinted line with the sanitized code and message, plus "Retry" when the run ended |
| Completion | `completion` | Completion report card (as in §5.3), with a link to review |
| Discarded attempt | `attempt_discarded` | Drop the partial output of that attempt; show "Retried" if it was visible |
| Follow-up delivery | `message_delivery` | Queued follow-ups show "queued", then "delivered" or "not delivered (run ended)" |

**Tool status** (`succeeded`, `failed`, `started`, `skipped`,
`interrupted`) shows as a muted suffix. Failures use the error colour.

#### Inline interaction card

- **Title** in plain language: "Run tests?", "Write outside workspace?" or
  the question text.
- **Detail line:** the tool, sandbox posture and network state.
- **The exact command or target**, in monospace.
- **Buttons:** only the decisions advertised for that prompt. One primary
  button (allow once, or the first choice). Deny is a quiet text button.
- **After answering**, the card collapses into one line, e.g. "Allowed once
  · 12:04".

#### Composer

- Multi-line input with `@` file mention (completion from the workspace),
  `/` commands and image paste. Image paste needs uploads, which the
  protocol does not support yet (gap G6).
- **While a goal run is active**, sending queues a follow-up to that run
  (limit 64). The UI shows the queue count. Outside a goal run, a busy
  agent refuses new messages with "Agent is busy — stop or wait".
- The composer has one action position. Send starts an idle turn. Queue
  submits a follow-up to an active goal. Stop appears when running and a
  message cannot be submitted, preserving the draft. The command palette
  and stop shortcut remain available while composing a goal follow-up.
  A brief disabled receipt protects against a second click. Stopping…
  remains until lifecycle confirms interruption.

#### Context panel

The panel leads with Current step while running, then Changed files, Goal,
Todos and usage. Current step names in-progress todos and their count, or
shows the goal when no todos exist. Idle sessions hide the step summary.
The sections use spacing and modest dividers.

1. **Goal:**
   - the objective and elapsed time (polled from the goal endpoint while
     visible; goal events update the state);
   - the state when it is not active;
   - buttons: Pause, Resume or Clear depending on state, and "Set goal"
     when there is none.
   - Setting a goal never starts a run; the UI says so and offers "Start
     working".
2. **Todos:** "N of M", then one row per todo: an open circle, an amber
   ring for in progress, and filled for done (done text muted).
3. **Context:**
   - window usage bar (tokens used / window), cache hit rate when the
     provider reports it, and session cost;
   - a link to the full context breakdown (a `/ctx`-style report).
4. **Changed files:**
   - per-file +/− for files changed by this session (peer-attributed
     changes excluded);
   - "Review changes" opens Review.

#### Plan-mode entry

The mode is shown in the top bar. Switching to plan mode opens the Plan
canvas (§5.4) for the same session.

#### States

- New session: an empty transcript with suggested first prompts from
  recent activity. There are no canned marketing examples.
- Read-only peer session (owned by the TUI or another client): the composer
  is disabled with "Open in TUI", and prompts are not answerable here.

#### Focus variant

Mockup: `b-focus`. The console may offer a focus layout (⌘\\):
- sidebar and context panel hidden;
- goal and todo summary moved into a single line above the transcript;
- the command palette used for everything else.

The same components apply.

### 5.3 Review

Mockups: `d2-review-comments` (target), `d-review` (earlier variant, still
the reference for the completion report panel).

**Purpose.** Review a run's whole change set, comment inline, turn
comments into agent work, and accept, rewind or fork.

**Header:**
- back link to the console;
- run identifier;
- comment summary: "4 comments · 1 being fixed · 1 answered · 1 draft";
- buttons: "Accept all fixes", "Send N open comments" (primary), and
  "Rewind to before run" / "Fork from here" (when #238 / #9 land).

**Left: file list.**
- Files changed by the run, each with the count of open comments.
- Next unviewed skips viewed files and retains the current path filter.
- A separate group "Not touched by run" lists dirty files the user owns, so
  nobody mistakes them for agent work.

**Centre: diff.**
- Unified by default, with split available; the choice is remembered.
- Changed words in paired old and new lines receive an additional tint.
  The full line stays selectable and retains its original comment anchor.
- Syntax highlighting may come later.
- Line numbers on both sides.
- Hunks expand to show more context.

**Inline comment threads** are anchored to a line range. A thread contains:
- **The author's comment, with an intent:**
  - **Ask:** the agent answers and must not edit;
  - **Fix:** the agent may edit, limited to that file;
  - **Note:** stays with the reviewer, nothing is sent.
- **State:**
  - draft (not sent);
  - open (sent, not started);
  - working ("answering…" or "fixing…");
  - answered;
  - fixed (waiting for you);
  - accepted;
  - undone;
  - resolved.
- **Agent replies:**
  - an Ask gets an answer as text;
  - a Fix gets a mini diff plus the verification it ran (the command and
    its result), with **Accept**, **Undo fix** and **Reply** buttons.
  - Nothing is ever accepted automatically.
- **New-comment box:**
  - text input;
  - Ask / Fix / Note radio group;
  - "Add to review" saves a draft; "Send now" sends one comment
    immediately.

**Right: review queue and completion report.**
- **Comments list:** every comment with a state dot, text, location and
  intent. Clicking one scrolls to it.
- **"Send open comments as"** offers two modes:
  - **one follow-up in this session:** the agent sees all comments
    together;
  - **an agent per comment** (default): subagents run in parallel, each
    with a write scope limited to its file; fixes to the same file run one
    after another.
- **Agents list:** each running or finished comment agent, with state, time
  and cost.
- **Completion report**, from `completion.report`:
  - the overall verification status;
  - each check with a pass, fail or not-run marker and its detail (for
    example "integration suite not run — needs network");
  - permissions asked and allowed, sandbox posture, and the self-review
    result.
  - The panel states that it is built from bonsai's ledgers, not from the
    model's summary.

**Conflicts.** When two agents' worktrees touch the same lines, the file
row and the thread show "Conflicts with <agent>", and Accept is disabled
until the conflict is resolved.

For a worktree review, verification from the selected or last run appears
above Merge. Its commands remain expandable across file navigation.
Recheck merge refreshes mergeability only.

**Worktree runs.** For an isolated run, the final actions are **Merge
back**, **Keep as branch** and **Discard**, matching recovery worktrees.

### 5.4 Plan canvas

Mockup: `f-plan-canvas`.

**Purpose.** Shape a plan with the plan agent before any code changes,
then hand it to the coding agent.

**Header:**
- back link;
- "Plan mode · read-only" badge;
- plan title;
- view tabs: Document, Board, Graph;
- buttons: Export, Save, and "Start coding →" (primary; the same as TUI
  `/start`).

**Left: outline.**
- Sections and phases; a dot marks the section the agent is editing now.
- "Saved plans" lists saved plans (`/plans`); opening one is a load action.

**Centre, Document view:**
- The title, then sections (Goal, Context, Approach, Risks, and others)
  rendered from the plan document.
- **Phases** are blocks with tasks. A task row shows:
  - a status box (todo, in progress, done);
  - the title;
  - the files it touches;
  - its dependencies ("after 1"; see gap G9).
- **Live drafting.** The section or phase the agent is writing has a
  dashed outline and "bonsai is drafting…". Text streams in, and the
  outline updates from `plan` events.
- **Selection comments.** Selecting text and commenting creates a comment
  bound to that range. It can become "Revise section" (sent to the
  planner) or "Add as finding".

**Board view:** phases as columns and tasks as cards, with status and
files.

**Graph view:** tasks as nodes and dependencies as edges, grouped by phase.
Both views are read-only projections of the same plan. Edits go through
the planner, or through direct task-status toggles.

**Right panel:**
- **Findings:** from `plan_findings`, each with severity (high, medium,
  low) and status; resolved findings are struck through. Clicking a
  finding highlights the associated section.
- **Pending selection comment** (if any).
- **Planner chat:** the plan-mode conversation, the same transcript
  component as the console but compact, plus a composer.

**Rules:**
- In plan mode the agent is read-only, so the UI shows no edit cards.
- "Start coding →" switches the session to coding mode with the plan as
  context, then navigates to the console.

### 5.5 Phone

Mockup: `e-mobile`.

**Purpose.** Answer and steer while away from the desk.

**Layout** (single column, 390 px reference):
- **Header:** session title, goal state with timer, project, todos count
  and cost.
- **Body:** a compact transcript of the last few tool lines and the latest
  assistant text, then any pending interaction card with large touch
  targets: the primary button 48 px tall, the others 44 px.
- **Footer:** a "Steer the run…" input (queues a follow-up during goal
  runs) and a round Stop button.
- **Mission control on phone** is a list grouped by "Needs you", "Running"
  and "Recent", not a board.

**Rules:**
- No hover-only affordances.
- Every action has a visible control.
- The tap target minimum is 44 px.

### 5.6 New agent dialog (no mockup yet)

Opened from "+", "+ New goal", or ⌘K → "New agent".

**Fields:**
1. **Project:** a picker of known projects. Untrusted projects are marked
   "restricted" with an explanation (D2).
2. **Isolation:**
   - "Own worktree" is the default when another agent is active in the
     same project;
   - "Source checkout" is the alternative;
   - a branch name is optional.
3. **Mode:** coding or plan.
4. **Model:** defaults to the project's last model.
5. **Autonomy:** defaults to `ask`, capped by the operator level.
6. **Goal objective:** optional. With a goal, the card goes to Running once
   started; without one it is an ordinary session.
7. **First message:** required to start a run. Setting a goal alone does
   not start one.
8. **Budget:** optional per-session caps (cost, turns, time). The hub's
   global cap applies regardless.

**Actions:** Start (spawns the worker, sends the first message and opens
the console) and Cancel.

**Validation:** when the concurrency cap is reached, Start becomes "Queue"
with an explanation.

### 5.7 Hub settings (no mockup yet)

- **Projects:** path, trust state (read-only, D2), last activity and
  session count. A project can be removed from the list; this does not
  delete data.
- **Limits:** global daily cost cap, max concurrent agents, idle worker
  reap timeout.
- **Notifications:** on/off per event kind (approval, question, done,
  failed).
- **Appearance:** System theme by default, with Light/Dark overrides and density.
  Preferences are local to the browser's UI address and never change authority.
- **About:** hub and worker versions and the API version
  (`Bonsai-API-Version`).

The Providers section and `/authorize` open the same compact connection dialog. Operator tokens may configure credentials over the authenticated same-origin API; ordinary workspace and session tokens cannot manage providers. Credentials are cleared from the form on submission and close.

---

## 6. Visual design

### 6.1 Direction

- **Calm.** Information density comes from typography and alignment, not
  boxes.
- **Colour is reserved** for state (needs you, running, error), diffs and a
  single accent.
- **No decoration:** no gradients, no emoji, and no card borders where
  spacing does the job.
- **Visual continuity with the TUI.** The palette derives from the TUI
  theme (`src/tui/theme/mod.rs`) so both surfaces read as one product.

### 6.2 Tokens (dark and light)

| Token | Dark | Light | Use |
| --- | --- | --- | --- |
| `bg` | `#0e110e` | `#f5f7f3` | Page |
| `surface` | `#131813` | `#fbfcf9` | Prompt cards, composer |
| `surface-active` | `#1a201a` | `#e7ece2` | Selected row |
| `hairline` | `#1f251e` | `#dbe1d5` | Column dividers |
| `border` | `#2c3429` | `#bdc8b5` | Cards, nonessential boundaries |
| `control-border` | `#708064` | `#718064` | Inputs and state markers (≥ 3:1) |
| `text` | `#e6e2d6` | `#20271d` | Primary text |
| `text-2` | `#cfd3c4` | `#36412f` | Paths, code identifiers |
| `muted` | `#a8ae98` | `#4b5843` | Secondary controls |
| `meta` | `#8e9a7c` | `#59664f` | Labels, timestamps, line numbers |
| `accent` | `#80b66c` | `#38642f` | Primary button, running |
| `attention` | `#d9b26a` | `#80580d` | Needs you, in progress |
| `on-accent` | `#0e110e` | `#ffffff` | Text on accent/attention fills |
| `link` | `#a9c9d1` | `#296575` | Links, plan-mode badge |
| `added` / `added-bg` | `#98cc91` / `#18261b` | `#2f652c` / `#e5f1e2` | Diff additions |
| `removed` / `removed-bg` | `#e5a08c` / `#241a17` | `#9d3625` / `#f9e9e3` | Diff removals |
| `error` | `#ec8c7b` | `#ae382c` | Errors, destructive |

System follows `prefers-color-scheme`; manual Light/Dark choices take precedence.
The saved choice applies before the stylesheet, without inline scripts or a
weakened CSP. Text roles meet 4.5:1 against their surfaces. TUI custom themes may
map onto these tokens later.

### 6.3 Type and spacing

- **UI font:** Inter. **Code font:** JetBrains Mono. Both may be bundled
  locally, because the assets must work offline; no CDN in the shipped UI.
- **Sizes:**
  - body 14.5 px;
  - meta 12 px;
  - code 12.5–13 px;
  - view titles 26 px (plan) or 15 px (bars).
- **Spacing:** a 4 px base, 26 px between transcript items, and
  20–24 px column padding.
- **Rows:** sidebar 28 px, buttons 30–36 px desktop and 44–48 px phone.

### 6.4 Pickers and lists

These follow the project rule:
- the selected row is marked with a leading ASCII `>`, with no reversed or
  background highlight (exception: the sidebar's active session, which is
  navigation state, not a picker);
- details go in a separate aligned column;
- in authorization lists, authorized providers are green and others use
  normal text.

---

## 7. Behaviour details

### 7.1 Streaming

- Deltas are coalesced per animation frame. There is never more than one
  DOM update per frame per agent.
- Markdown is parsed incrementally for the streaming tail only. Finished
  blocks are frozen and never re-rendered.
- The transcript auto-scrolls only when the reader is at the bottom.
  Otherwise a "N new" pill appears.

### 7.2 Long sessions

- The transcript is virtualized. Snapshot pages (≤ 100 items) load as the
  user scrolls up.
- Diffs and long outputs render lazily on expand.

### 7.3 Reconnect

- The `Last-Event-ID` cursor is kept opaque.
- On `reset` with `resync_required`, reconnect without a cursor and
  replace local state from the snapshot.
- Never treat a reset as complete history; paginate when needed.

### 7.4 Idempotency

- Every mutation carries a client-generated `request_id`, persisted before
  sending (session storage).
- Retries reuse the same id only for an identical request. After a crash
  or uncertain outcome, the UI shows the state reported by the server, not
  a blind retry.

---

## 8. Non-functional requirements

### 8.1 Performance budgets

| Measure | Budget |
| --- | --- |
| Asset bundle | < 105 KB gzipped, embedded in the binary, precompressed, immutable cache with hashed names |
| First render of a session | < 150 ms on loopback (snapshot + last page) |
| Delta to paint | ≤ 1 frame |
| 10k-item session | Smooth scroll, < 150 MB tab memory (ties to #249) |
| Mission control with 20 agents | < 16 ms per frame under combined event load |

A `tests/performance_baseline` case should replay a recorded event stream
against the built UI.

### 8.2 Accessibility

- Real `<button>`, `<a href>`, `<input>` and `<label>` elements throughout;
  everything is reachable by keyboard.
- Icon-only buttons have `aria-label`.
- Live regions:
  - interaction cards announce politely;
  - errors announce assertively;
  - streaming text is not announced token by token.
- Contrast is at least 4.5:1 for text, including meta labels.
- State is never conveyed by colour alone.
- Reduced motion is respected; there is no animated shimmer when
  `prefers-reduced-motion` is set.

### 8.3 Security

**Authentication:**
- Bearer tokens only: no cookies, no query credentials, no wildcard CORS.
- Browser bootstrap uses a single-use code passed in the URL fragment by
  `--open` (about 30 s time to live). The code is exchanged by POST for a
  scoped token that is held in memory only.

**Rendering untrusted content:**
- Model text, tool output, file content and web content are rendered with
  a sanitizing markdown renderer: no raw HTML, no inline event handlers,
  no `javascript:` URLs.
- Links show their destination domain and open with `noopener`.
- Images only come from server-provided payloads.

**Content Security Policy:**
- `default-src 'self'`;
- no inline scripts;
- `connect-src` limited to the hub origin.

**Restricted inputs.** The UI never sends system prompts, raw tool results,
arbitrary paths, safety settings or credentials. It sends only user text
and structured commands from the contract.

### 8.4 Implementation constraints

- **No frontend build step in `cargo build`.** Vanilla ES modules, a small
  store, and JSDoc types (optionally checked with `tsc --noEmit` outside
  cargo).
- **If the UI outgrows vanilla,** use Preact or Solid with a committed
  prebuilt bundle. Node never joins the Rust build.
- **Assets are embedded with `include_bytes!`** and served by the hub (and
  by `serve` in single-workspace mode).

---

## 9. Engine and protocol gaps

| # | Gap | Needed by | Notes |
| --- | --- | --- | --- |
| G1 | `bonsai worker`: server contract over stdio | All multi-agent views | Reuse `server::controller`; JSON-lines framing; contract tests |
| G2 | `bonsai hub`: registry, spawn/reap, fan-in, routing, auth | All | Router only; no engine logic |
| G3 | Session list metadata: title, goal state, pending count, cost, last activity | Sidebar, Mission control | Avoid N requests per render |
| G4 | Model and autonomy selection over HTTP | Top bar | Implemented: authorized model selection and scoped, durable per-agent autonomy; operator cap enforced on selection and admission |
| G5 | Browser bootstrap auth (`--open`) | All | See §8.3 |
| G6 | Uploads (image paste, attachments) | Composer | The preview has no uploads |
| G7 | Structured review comments: path, line range, intent, body | Review | Today only user text is accepted |
| G8 | Per-fix accept/undo and rewind/fork | Review | Builds on #238 and #9 |
| G9 | Task dependencies in the plan model | Plan Board/Graph | Implemented: stable task IDs, files, three-state status and validated dependency DAG; shared Document/Board/Graph, storage and exports |
| G10 | Plan selection comments → planner revision | Plan canvas | Implemented: revision/quote/range-checked `/plan/comments`, revise or record a finding through the read-only planner |
| G11 | Hub-level budget and concurrency cap | Mission control, New agent | Enforced before spawn and on usage events |
| G12 | Peer sessions (TUI) visible to the hub, read-only | Sidebar | From the peers registry |
| G13 | Cross-worktree conflict detection | Review | Done: `GET /sessions/{id}/worktree` dry-runs the merge; Review disables Merge and lists the files |

---

## 10. Phases and acceptance

1. **Worker mode (G1).**
   *Done when* the server contract fixtures pass over stdio and a worker
   drains safely when stdio closes.
2. **Hub skeleton (G2, G5, G3).**
   *Done when* one hub serves two workers in two projects, events are
   merged with per-agent cursors, and answers route to the right worker.
3. **UI MVP on the hub.** Views: sidebar, agent console, inline prompts,
   Stop, phone layout.
   *Done when* a browser can prompt, approve, see a diff and stop, on two
   agents at once. A `server_preview`-style test loads the page and drives
   the API it uses.
4. **Mission control (G11, G12).**
   *Done when* the board reflects goal states live, the approvals inbox
   answers across agents, and caps are enforced.
5. **Review with comments → agents (G7, G13).**
   *Done when* Ask and Fix comments run as scoped subagents, fixes are
   reviewable and undoable, and conflicts are shown.
6. **Plan canvas (G9, G10).**
   *Done when* live drafting, findings, selection comments and "Start
   coding" work.
7. **Rewind / fork (G8).**
8. **Tauri shell:** tray, native notifications, global hotkey.
9. **Protocol v1 freeze (#45).**
   *Done when* the hub UI and Zed/ACP both pass the shared permission,
   cancellation, recovery and diff workflow.

---

## 11. Open questions

- D1–D4 in §2.3.
- Should Done cards auto-archive after a merge or discard?
- Do comment agents count against the concurrency cap (proposal: yes, as
  children of their session's worker)?
- Should TUI custom themes map onto the UI tokens?
- Is the phone layout only remote approval, or also starting new agents?

Provider authorization: Settings → Providers and `/authorize` open the same compact dialog in desktop and browser. It supports API keys, compatible endpoint/model setup and Codex CLI cache import; it clears secret inputs on submission and close. Model choices refresh after success, with active agents retaining their current model.


Provider forms are schema-driven: `src/provider/settings.rs` supplies labels,
types, required flags, defaults, bounds and choices from the common catalog and
session state. `provider-fields.js` is shared verbatim between Settings and the
native first-run dialog, with transport and window lifecycle handled by their
thin adapters. Origin choices, credential policy defaults and context validation
are shared with the TUI; provider-specific rules do not live in JavaScript.
