# TUI guide

The terminal UI is a single-binary ratatui application: transcript, composer,
status surfaces, a plan canvas, and a set of modals. This page is the user
reference; the rendering architecture is summarized at the end.

## First-run setup

On the first onboarding screen, press `S` to skip setup and use the current
defaults; the wizard stays dismissed after a restart. `Esc` defers setup
without marking it complete. Configure a provider with `/authorize` or
`/wizard`, and other preferences with `/settings`. Skipping never grants
workspace trust. See [First run](getting-started.md#first-run) for the full flow.

## Layout

The header sits above the main workspace, composer and status line. At 10–17
rows the composer has one input line. Below 10 rows Bonsai keeps the draft,
moves the status to the header and pauses input until the composer fits.

- **Chat** uses the full width for the transcript.
- **Agent** can show a sidebar starting at 104 columns. After the welcome
  screen, the transcript expands when there is no work to show. The sidebar
  brings together tasks, recorded file changes, recent command failures,
  active background jobs and queued messages. A check summary comes from
  the last verification report and disappears when the transcript changes.
- **Plan** shows the canvas beside chat. Below 96 columns the two share a
  single pane. Press `Tab` to cycle from the composer to chat, the canvas
  and back. The canvas follows new edits while the planner writes. It returns
  to the summary when planning finishes and respects subsequent scrolling.

The **header** shows the bonsai brand, session id and status, workspace
badges (cwd, git branch, elapsed), and a right-pinned **context chip** — a
fill bar showing context usage percent and cost, colored by pressure (green
< 70%, amber ≥ 70%, escalating to red ≥ 95%). Click it to open `/ctx`. While a
run is active the elapsed badge also carries the clock the session budget is
charging — `⏱ 12m 4s · compute 9m 12s · wait 2m 51s`; see
[Runtime timing](timing.md).

The **status line** (under the composer) shows: a state dot (spinner while
busy), active agent, model — then only deviations from defaults: reasoning,
`smol`, `serenity`, the autonomy marker (amber rising to red at `yolo`), and
the sandbox posture. Attachment chips, queued-message hints, and waiting
peers appear on the same line. The terminal title mirrors state:
`[!] bonsai · <title>` when a modal needs attention, a spinner while busy.
`⚠ not authorized` appears if the active model's provider needs setup. In
the `/authorize` picker, green names mark authorized providers. The
leading `>` indicates the current selection.

Switching persona mid-run **never cancels the run** — peeking at the plan
canvas while the coding agent works is always safe. The status line shows
the pending switch as `Running → Selected` (e.g. `Coding → Planning`); the
new persona — and its [per-mode model](models.md#per-mode-models) — applies
when the run finishes or is interrupted, and the next message you send runs
under it.

## Transcript

Use `/goal <objective>` for work with a persistent objective. `/goal status`
shows its state and stop reason; `/goal pause`, `/goal resume`, and `/goal clear`
control it while retaining the conversation. Messages sent during work steer
the active objective. A restored session waits for explicit `/goal resume`.

Goal questions can remain pending while the agent does independent work.
**Tab** hides the question so you can type; `/questions` brings it back.
The recommended choice is assumed after 60 seconds unless the question declares
another timeout. **Enter** answers and **Esc** cancels. See
[persistent goals](slash-commands.md#persistent-goals) for lifecycle and limits.

Item types: user messages, queued user messages, assistant text (markdown
with syntax-highlighted code fences), reasoning summaries, tool cards,
execution groups, command output, diffs/edit cards, todo updates, completion
reports, errors, and blue peer-message cards.

- **Tool cards** show a status glyph (`?` awaiting permission, spinner,
  `✓`/`✗`), per-tool argument previews, live durations, and workflow
  classification (format/lint/test/build/check/git). File edits
  (`edit`/`write`/`apply_patch`) show the target path, or `first · N files`
  for multi-file patches, instead of the raw patch; long commands are cut to
  the free width so duration and result stay on one line. A failed command
  can show an exit code, a timeout or an interruption. Only an explicit
  refusal tied to that call gets a denied label. A refused edit adds no
  changed file or line count.
- **Execution groups** fold a multi-tool turn into one card with a summary
  row (`done/failed/running`, `+N more tools`); Enter expands, arrow keys
  select a tool inside, Enter opens its detail, `d` opens its diff.
- **Detail views** — Enter on any focused block opens the full scrollable
  text (complete reasoning, full tool output, diff preview). A tool's detail
  modal leads with a one-line status header and, for edits, the changes
  (file count and +/− totals) before anything else; authorization shows as
  one verdict line rather than the raw audit record.
- **Run endings** — a turn that ends normally adds nothing. A run that is
  interrupted, blocked, or fails ends with one plain-language status line
  saying what happened; the technical detail stays in the completion report
  and logs.
- **Scrolling** — the view follows the bottom; scrolling up shows a floating
  `↓ N new messages (Ctrl+End)` pill. `Shift+↑/↓` extends keyboard
  selection; `Ctrl+A` selects all.
- **Mouse** — wheel scrolls per region; click/double-click/triple-click
  select by position/word/line; drag extends (with edge auto-scroll);
  release copies the selection once. Clicking a modal scrim dismisses it
  like Esc (prompts deny). Tool cards, the context chip, the jump pill, and
  the scrollbar are all clickable.
- The empty transcript starts at the top of the welcome instructions. Scroll
  down to read the rest in a short terminal. `/bonsai` replants the tree.

### Serenity mode

`/serenity` toggles a calm, presentation-only view — behavior, stored
transcript, and reasoning settings are untouched. While the model reasons
you see an animated placeholder instead of streaming thought text; finished
thoughts settle into a bucketed label ("Quick thought" … "Went deep").
Multi-tool groups fold to their one-line summary. Nothing is lost: Enter
opens the full reasoning, and copying copies the real text. The choice is a
global preference and survives restarts.

### Notifications

When a run that took 10 s or longer finishes, or an approval or question
starts waiting on you, the TUI rings the terminal bell and sets the window
title (`bonsai · done` / `bonsai · needs your input`); the title goes back to
`bonsai` once work resumes. `BONSAI_NOTIFY=desktop` also sends a desktop
notification (`osascript` on macOS, `notify-send` on Linux) and
`BONSAI_NOTIFY=off` turns all of it off. Notification text is fixed and never
includes prompts, paths, or code.

### Accessibility

`--reduced-motion` freezes spinners and shimmer animations;
`--screen-reader` switches to a linear labelled transcript in the normal
buffer without mouse capture or the alternate screen. Monochrome and
high-contrast theming are covered in [Theming](theming.md).

### Settings

Open `/settings` and move with `↑` and `↓`. Headers group the model, autonomy,
self-review, context, credentials, appearance, diagnostics, and sandbox controls;
navigation skips these headers. Theme and serenity live under Appearance,
and the support log lives under Diagnostics. Budgets and Session alerts start
collapsed. Focus a section and press `Enter` or `Space` to expand or collapse
it. Change a choice with `←` or `→`. When a row shows multiple options,
brackets mark the current value. Changes apply immediately.

## Composer

- **Multi-line** editing with wrapping; `Enter` submits, `Alt+Enter` /
  `Shift+Enter` insert a newline. Undo/redo (`Ctrl+Z` / `Ctrl+Y`), word
  navigation and deletion, `Ctrl+A` select-all, history (`Alt+↑/↓` or
  `Ctrl+P/N`, 200 entries).
- **Composer shortcuts** — `Ctrl+B` / `Ctrl+F` move one character backward /
  forward, `Ctrl+E` moves to the end of the current line, and `Ctrl+D` deletes
  forward (or deletes the selection). `Ctrl+A` keeps select-all; `Home` moves
  to the beginning of the current line. These editing shortcuts apply when
  the composer has focus. `/keys` lists them in the TUI.
- **Paste chips** — a paste longer than 3 lines / 200 chars collapses into
  an atomic `[Text N]` chip (images via `Ctrl+V` become `[Image N]`); chips
  expand into tagged blocks on submit. Pastes are secret-scanned: a live
  credential is refused outright. Hard limit 256 KiB.
- **@-mentions** — `@path` fuzzy-completes project files (`@{path with
  spaces}` for the braced form). Mentioned files are injected as a
  structured context section with line numbers and count as reads
  (64 KiB/file, 256 KiB total; hidden/binary/out-of-tree paths refused).
- **Completion popup** — `/` lists commands (ranked, `/model` pinned);
  argument completion covers providers, models, themes, sessions, autonomy
  levels, and more. `Tab` accepts; `Enter` on a fully-typed command submits
  as typed.
- **While the agent runs** — `Enter` queues the draft for the next turn. Once a
  message is queued, `Esc` promotes the newest queued message to a steer, stops
  only the foreground turn, and continues under a fresh foreground turn;
  detached subagents keep running. `Esc` never submits the live draft and does
  not stop a run when no message is queued. `Ctrl+C` cancels the whole run tree.
  Withdraw a pending message with `Up` on an empty composer, or cancel a focused
  pending item with `Delete`. Busy-incompatible slash commands open the
  busy-command modal
  ([details](slash-commands.md#behavior-while-the-agent-is-running)).

## Keybindings

Keybindings are fixed (no user keymap file). The essentials:

| Key | Action |
| --- | --- |
| `Ctrl+C` | staged: cancel the run tree → arm exit → confirm exit |
| `Ctrl+Q` | quit |
| `Enter` while running | queue the draft for the next turn |
| `Tab` | accept completion or cycle focus: composer → transcript → sidebar/plan |
| `Shift+Tab` | cycle persona (coding → plan → enabled custom agents); each mode brings [its own model](models.md#per-mode-models), and switching never cancels a running turn |
| `1` / `2` (outside composer) | agent / plan view |
| `Alt+M` | cycle autonomy (never lands on yolo) |
| `Alt+I` | implement plan (`/start`) |
| `Alt+T` / `Alt+S` | tasks view / subagents view |
| `Ctrl+G` (or `/select`) | copy mode: release mouse capture for native terminal text selection (toggle; a `⊙ select` marker shows while it's on) |
| `Ctrl+T` | cycle focus pane |
| `Ctrl+End` | jump transcript to latest |
| `F8` while idle | draft the active or next pending task. With an existing draft or attachment, preview the suggestion separately. Nothing is sent. |
| `Esc` while running | if a message is queued, steer it by stopping only the foreground turn; never submits the live draft |
| `Esc` otherwise | progressive: dismiss popup → clear selection → clear draft → close modal |

Full editing/selection/scroll tables are in `/keys` inside the app.

Use the keys shown in the active popup. `PgUp` and `PgDn` scroll reading
views and the review pages of the agent, memory and local model wizards.
The usage dashboard remembers each tab’s position while open. A priced
subtotal may be available even when the total cost is unknown.

For a file change, `A` or `Enter` allows once and `D` or `Esc` denies.
Where available, `S` grants session access. `P` and `N` open a second
decision to save a project allow or deny rule. Press `Y` to save the rule
or `Esc` to return undecided. Some command prompts offer a different
scope for `Enter`. Check the prompt before accepting. A sandbox escape
has no project option. If an approval is hidden by a resize, restore at
least 40 columns and 10 rows to approve.

In the model picker, `←/→` switch the provider/model/reasoning panes, typing
filters, and a bare letter in the reasoning pane binds a
[model shortcut](models.md#model-shortcuts); the picker's footer spells these
keys out and only shows where the model list came from when that matters
(catalog drift or an unverified live model). In the `/ctx` ledger view:
`p` pin, `d` drop, `s` stub, `r` restore.

## Modals and pickers

Onboarding wizard, help (`/help`, `/keys`), model picker, theme picker
(live preview), settings, mode picker, all permission prompts (command,
sandbox escalation, web domain, MCP tool, hook trust, question, API key),
agent browser + composer wizard, subagent view, task list, peer list,
`/ctx` context inspector, episodes, usage dashboard, session picker, plan
pickers and confirms, review-scope picker, provider manager + local-model
wizard, MCP servers, skill manager, memory manager + add wizard, sandbox
status, and detail overlays (tool, block, diff, plan finding). Every prompt
modal triggers the `[!]` terminal-title attention marker.

## Rendering architecture (brief)

- **One event loop** (`src/tui/run/event_loop.rs`): draws at 100 ms while
  busy / 1 s idle, polls crossterm at 50 ms, flushes changed session
  snapshots every 500 ms off the input path.
- **Reducer pattern** (`src/tui/app/`): all state mutation flows through
  `AppState::reduce` on the render task, via a chain of sub-reducers (input
  → scroll → transcript → groups → context view → pickers → modal → core).
- **Agent → TUI events**: the agent writes to the `SharedSink` trait; the
  TUI sink forwards every callback (`assistant_delta`, `tool_started`,
  `attempt_discarded`, …) over an unbounded channel into the reducer. A
  discarded provider attempt retracts exactly its streamed cells.
- **Per-item render cache** (`src/tui/widgets/transcript/layout.rs`): items
  are pre-wrapped and cached against item revision stamps, per-frame render
  inputs, and a global fingerprint (width/theme/mode), so painting is
  O(viewport).
- **Terminal robustness**: kitty keyboard enhancements are probed before
  being enabled; a dead controlling terminal is detected three ways (CPU-
  share heuristics on empty polls, a stdin `POLLHUP` pre-check, and a
  watchdog thread that exits a wedged loop) so an orphaned session never
  spins a core.
- **Themes** are semantic-role palettes, runtime-switchable; see
  [Theming](theming.md).
