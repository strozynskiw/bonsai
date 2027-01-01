# TUI guide

The terminal UI is a single-binary ratatui application: transcript, composer,
status surfaces, a plan canvas, and a set of modals. This page is the user
reference; the rendering architecture is summarized at the end.

## First-run setup

Setup has two screens: connect a provider, then choose workspace trust with the
sandbox and autonomy in view. Press `S` on the first to skip setup for good;
`Esc` puts a screen off until the next launch. Skipping never grants workspace
trust. A task sent without a connected provider waits in the composer until you
connect one. See [First run](getting-started.md#first-run) for the full flow.

## Layout

The header sits above the main workspace, composer and status line. At 10–17
rows the composer has one input line. Below 10 rows Bonsai keeps the draft,
moves the status to the header and pauses input until the composer fits.

- **Chat** uses the full width for the transcript.
- **Agent** can show a sidebar starting at 104 columns. After the welcome
  screen, the transcript expands when there is no work to show. The sidebar
  brings together tasks, recorded file changes,
  active background jobs and queued messages. The original tree uses
  spare rows below short checklists and disappears when space is tight
  or screen-reader mode is on. A check summary comes from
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
`smol`, `tiny` or `pure`, `serenity`, the autonomy marker (amber rising to red at `yolo`), and
the sandbox posture. Attachment chips, queued-message hints, and waiting
peers appear on the same line. The terminal title mirrors state:
`[!] bonsai · <title>` when a modal needs attention, a spinner while busy and
`[done]` after a long run.
`⚠ not authorized` appears if the active model's provider needs setup. In
the `/authorize` picker, green names mark authorized providers. The
leading `>` indicates the current selection.

Switching persona mid-run **never cancels the run** — peeking at the plan
canvas while the coding agent works is always safe. The status line shows
the pending switch as `Running → Selected` (e.g. `Coding → Planning`); the
new persona — and its [per-mode model](models.md#per-mode-models) — applies
when the run finishes or is interrupted, and the next message you send runs
under it.

## Classic Bonsai and Changes

Classic Bonsai is the default conversation layout. The branch takes priority
on narrow screens. Wider headers include token counts beside the context
meter. The original growing tree appears on the empty welcome screen and
gives its space to tasks and activity when work starts. Successful edits
show up to two changed lines in the transcript.

- `F9` or `/work` opens tasks, recorded files, verification checks, results,
  subagents, background commands and queued messages. `Tab` and `Shift+Tab` move between
  populated sections. Select a row with the arrow keys and press Enter to
  inspect it. Click a sidebar file to review its patch. Failed commands stay in Work under Results.
  `f` filters recorded edits by path, newest first within each file. Work
  counts each path once and totals its recorded changes across operations.
- In **Jobs**, press Enter on an agent to read the result, prompt and steps.
  A command opens at its last captured output. Press Esc and F5 to refresh.
  A **Recorded** row shows the saved call and its status at capture. Long
  saved receipts are marked as truncated. Use `/subagents` for live runs,
  `/tasks` for background commands, `/agents` for definitions and `/peers`
  for other sessions in this project.
- In Work, press `g` for a separate, read-only Git snapshot. Press `g` again
  to refresh. The two status columns show staged and unstaged changes.
  `??` marks untracked files. This is Git's view of the project, excluding
  submodules. It cannot establish authorship. A file can have several
  recorded edits and no net change in Git.
- Work opens on the active task or the first pending task. The sidebar
  keeps that task in view as you resize. Scroll manually to read another
  task. When the current task scrolls out of view, click its number on the
  bottom border or press Enter with the sidebar focused and no link selected.
  The same control returns to the live phase while browsing a different phase.
  A new checklist or phase also resumes following.
- Tab to the sidebar and press ↓ after the last task to select its links.
  For a long checklist, press End then ↓. Use ↑ and ↓ to choose a file,
  check, or shortcut and Enter to open it. Esc returns from a patch to
  the selected link. Press Esc again to return to the composer.
- Click `F8 · Draft next step` or press F8 to prepare a message. If a draft
  is already open, Bonsai previews the suggestion separately. In Work,
  select any active or pending task and press F8 or click the F8 hint to
  draft that task instead. Esc returns from the preview to your selection.
  Drafts stay in the composer until you send them.
- A check shows its recorded outcome, attempts and input comparison at
  delivery. Wide screens preview the recorded command output. `o` opens it
  at full width when the invocation and command match uniquely. A shell exit
  status alone cannot establish what was verified. For checks with a recorded
  input fingerprint, `b` compares those inputs with the current workspace
  and timestamps the result. It never reruns a check.
- `F7` or `/find` searches retained messages, tool output and patches in
  this session. Type a case-insensitive filter. Find underlines the first
  match on each line and shows up to 500 results.
  Press Enter to read the match, then `n` for the next result or `N` for
  the previous one. Both wrap around. `Esc` returns to the selected result.
- `/search` opens a search box for saved messages across all projects.
  Type a phrase and press Enter, or use `/search parser` directly. Matches
  stay in the chat with the project and session ID. Esc cancels the search.
- `/config`, `/hooks`, `/goal` and `/lsp` show temporary reports. Press Esc to
  return to the conversation. Empty states such as `/questions` with no
  pending questions disappear automatically.
- `/changes` opens **Changes** on the first file in path order, or resumes
  your last inspected line. For files edited repeatedly, **Overall** compares
  the first recorded version with the final result. Press `e` to see the last
  individual edit and again to return. Press `f` to choose a file or revision.
  If recorded patches are incomplete, review the individual edits instead.
  Switching files preserves each position during the visit. With no patch it
  opens Work.
  Click `/changes · Review edits` in the sidebar or press `d` on a selected
  transcript edit to open a patch. Files that a shell command changed are
  included, except binary, credential and very large ones. Use `[` and `]` to move between changes,
  on into the file's earlier and later edits,
  `←` and `→` to pan, and `c` to copy the selected source line.
- At 104 columns or more, `v` switches between unified and split views.
  In split view, `↑`, `↓`, `Page Up` and `Page Down` follow the aligned rows.
  Use `Tab` or `Shift+Tab` to switch between Before and After. Narrowing
  the terminal keeps the selected source line in the unified patch.
- Select a diff line and press `Enter` or `a` to ask a question. Press `r`
  to request a fix. You can also click **Ask** or **Fix** in the footer.
  Type your comment and use `Tab` to switch intent without losing the text.
  `Esc` keeps a nonempty comment in memory on its original diff line, marked
  with `*`. In a patch, `d` jumps to the next unfinished comment and `D` to
  the previous one, wrapping across files and revisions. The `f` picker marks
  those edits **Draft**. Press `Enter` on the marked line to resume typing
  at the same caret.
  `Ctrl+U` clears the comment. Press `Esc` after clearing to discard it.
  `Enter` in the comment prepares a chat draft with the file, line and nearby diff.
  Review it and press `Enter` in chat to send it under your current permissions.
  Ask requests an explanation without edits. If the composer already has a
  draft, `Ctrl+Y` copies the review instead of replacing that draft.
- `w` opens **Why this change?**. If available, `s` opens the earlier request.
  With a retained hunk, `q` previews a question with up to 12 lines around
  the selected line. Copy it with `c` or press `i` to insert it into an empty,
  visible, idle composer.
  Sending the draft is a separate action and may incur model charges.

In Find and the recorded file picker, `←` and `→` move the filter cursor.
Hold `Ctrl` to move by word. `Ctrl+A` and `Ctrl+E` jump to either end of
the filter. `Backspace` and `Delete` remove text on either side of the cursor,
`Ctrl+W` removes the previous word, and `Ctrl+U` clears the filter.
Pasting inserts the first line at the cursor. `↑`, `↓`, `Home` and `End`
still move through results.

`Esc` goes back one level. Work and Find take snapshots so fresh output
cannot move the line you are reading. Press `F5` in either list to refresh.
Find keeps the query and cursor. Work keeps the selected record when it is still
available. Jobs open at the end of their captured output. Use `Home` for
details and `End` for the last line. `F5` is local to these lists and does
not retry a request, run Git or repeat an input comparison.

Browsing recorded work is local. Only explicit Git inspection and input
comparisons read the workspace. Both require a trusted project and skip
repositories with external clean or process filters.
Input comparison also skips configured filesystem monitors. Neither action
sends a model request. `/review` still starts the separate agent review workflow.

Start Bonsai with `BONSAI_CHANGE_NOTES=1` to let the model include a short,
public `change_note` with `edit` and `write` calls. The optional note belongs
to the whole operation and is stored with its arguments. It provides no
verification of the current code. An edit without a note shows “No saved
explanation”.

## Transcript

Use `/goal <objective>` for work with a persistent objective. `/goal status`
shows its state and stop reason; `/goal pause`, `/goal resume`, and `/goal clear`
control it while retaining the conversation. Messages sent during work steer
the active objective. A restored session waits for explicit `/goal resume`.

For an agent question, press **F2** for **Other…** to type an alternative.
To add a note to an option, highlight it and press **F3**. For several
choices, mark them with **Space** before pressing **F3**. Enter one line
up to 512 UTF-8 bytes. **Enter** sends the answer. **Esc** returns to the
list without sending. Trust decisions and structured forms keep their
original choices.

Questions can remain pending while the agent does independent work.
Questions and recorded choices remain visible when routine calls are folded.
Each question's row shows whether it was answered, cancelled or timed out,
also after you resume the chat.
**Tab** hides the question so you can type; `/questions` brings it back.
The status line keeps that command until every hidden question is settled.
With a goal, the recommended choice is assumed after 60 seconds unless the
question declares another timeout; a question [from an MCP server](mcp.md#questions-from-a-server)
is cancelled instead. **Enter** answers and **Esc** cancels. See
[persistent goals](slash-commands.md#persistent-goals) for lifecycle and limits.

Item types: user messages, queued user messages, assistant text (markdown
with syntax-highlighted code fences), reasoning summaries, tool cards,
execution groups, command output, diffs/edit cards, todo updates, completion
reports, errors, and blue peer-message cards.

- **Text and code** use different widths. Prose wraps at 110 columns.
  Fenced code and tables can use the full chat width. A `↪` in the left
  edge of a code block marks a continuation. Select code across rows to
  copy the original lines without the frame, padding or wrap markers.
- **Lists and quotes** in replies keep their indentation when you resize
  the terminal. Wrapped lines align with the item text, and each quoted
  line carries the quote bar. Copying a selection omits the extra padding.
- **Thinking** shows up to six dimmed lines while the model reasons.
  When the answer starts, the preview folds to a row such as
  `✦ thought · 3.2s`. The time runs from the first reasoning text and
  is omitted for restored history. Press Tab, select the row with the
  arrow keys, and press Enter to read the full summary.
- **Tool cards** show a status glyph (`?` awaiting permission, spinner,
  `✓`/`✗`), per-tool argument previews, live durations, and workflow
  classification (format/lint/test/build/check/git). Consecutive successful edits to
  one file share a heading with the project-relative path and the net line
  change. Editing a new line twice still counts as one addition. If the
  recorded previews cannot establish the net change, the total is unavailable.
  Each preview shows a removed and added line when available.
  Click a preview for that call or use `/changes` to review the patch.
  Long commands are cut to the free width so duration and result stay on one line. A failed command
  can show an exit code, a timeout or an interruption. Only an explicit
  refusal tied to that call gets a denied label. A refused edit adds no
  changed file or line count.
- **Permission prompts and questions** open once typing has paused for a second,
  so a letter meant for the draft never answers one. The tool card shows `?` in
  the meantime.
- **Plan** groups show the action and its subject. For example, after a
  successful draft you might see `Drafted plan Support parentheses`, then
  `Updated section Implementation details`. Select a call and press Enter
  to see the registered tool name. In the browser, expand the card to see
  the same identifier.
- **Live Bash output** shows up to five recent lines under the command.
  Click the command or its output to follow the retained stream in Results.
  Scroll up or press Home to pause following. End resumes it. A successful
  call collapses to a row. A failed call keeps recent diagnostics visible.
  This view is read-only and the composer keeps your draft.
- **Execution groups** fold successful read-only inspections. Enter expands
  a group, arrow keys select a call, and Enter opens its details. Edits,
  running calls and failures stay visible in Classic Bonsai.
  Grep and Glob show the search pattern and directory. Grep includes
  file filters such as `!**/tests/**`. Find (`F7`) searches these fields
  even when the query returned no matches. The Results tab groups matches
  by file and marks external data as untrusted. Raw keeps the full warning.
  Work and Find identify failed Edit and Write requests by filename.
  These requests stay out of the changed files list.
  File reads show the requested lines (`L7–9`, or `L7+` for an open-ended
  request) or symbol beside the path. Work (`F9`) keeps that information
  beside failed reads. Find (`F7`) searches those labels and accepts exact
  outcomes such as `failed`, `denied`, `interrupted` or `exit 1`.
  The output can cover a different range. Its original line numbers stay
  intact, and `Output 2/5` means the second row of the recorded result.
- Chat uses readable summaries such as **Search** and **Edit**. Open a tool
  for its exact name and recorded arguments. If command output is shortened,
  the result keeps the available lines and names the saved output file when
  there is one. Opening details does not repeat the command.
- **Tool details** open on `1 Results`, including recorded changes for edits
  and for shell commands that wrote to the project.
  A recorded task update groups active and pending tasks above completed
  and cancelled ones. Warnings and partial updates stay in their original form.
  Use `2 Command` for the full shell command or other tool arguments,
  `3 Access` for permission records and the call ID, and `4 Raw` for the
  retained text with its original framing. Click a tab, use Left/Right,
  or cycle with Tab and Shift+Tab. Each tab keeps its reading position
  until you close the details. Checking Command or Access leaves a paused
  Results view paused. If the live preview rolls past the text you were
  reading, Results keeps that preview even after the command finishes.
  Press End in Results to follow again or jump to the finished output.
  Truncated commands show the recorded last lines below the saved file path.
  Press `F7` or `/` to find text within the current tab. The search treats
  punctuation literally and ignores case. Use `Enter` or `↓` for the next
  match and `Shift+Enter` or `↑` for the previous one. `Esc` leaves Find
  at the selected line. Switching tabs closes the search.
  If a permission prompt or question interrupts you, answering it returns
  to the same tool tab and search. Live output keeps following unless you
  paused it.
  Press `d` to open an available diff. In `F9` Work, Enter on a completed
  Bash call opens the same details. Esc returns to the selected row.
- **Completion reports** keep the file list and check summary on separate
  lines. Select a report in Chat and press Enter to inspect each recorded
  command, its status, exit code if available, and any retries. A passing
  command can still leave the final files unverified. Use F9 → Checks
  to inspect the recorded inputs and available output.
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
starts waiting on you, the TUI rings the terminal bell. The window title then
starts with `[done]` until work resumes, or with `[!]` while something waits
on you. `BONSAI_NOTIFY=desktop` also sends a desktop notification (`osascript`
on macOS, `notify-send` on Linux). `BONSAI_NOTIFY=off` turns off the bell, the
notification and `[done]`. Notification text is fixed and never includes
prompts, paths, or code.

### Accessibility

`--reduced-motion` freezes spinners and shimmer animations;
`--screen-reader` switches to a linear labelled transcript in the normal
buffer without mouse capture or the alternate screen. Monochrome and
high-contrast theming are covered in [Theming](theming.md).

### Settings

Open `/settings` and move with `↑` and `↓`. Headers group the model, autonomy,
self-review, context, credentials, appearance, composer, diagnostics, and sandbox
controls;
navigation skips these headers. Theme and serenity live under Appearance,
and the support log lives under Diagnostics. Budgets and Session alerts start
collapsed. Focus a section and press `Enter` or `Space` to expand or collapse
it. Change a choice with `←` or `→`. When a row shows multiple options,
brackets mark the current value. Changes apply immediately.

## Composer

- **Multi-line** editing with wrapping; `Enter` submits, `Alt+Enter` /
  `Shift+Enter` insert a newline. Undo/redo (`Ctrl+Z` / `Ctrl+Y`), word
  navigation and deletion, `Ctrl+A` select-all, history (`Alt+↑/↓` or
  `Ctrl+P/N`, 200 entries). The input grows with the draft, up to 12 lines or
  a third of the terminal, then scrolls. Sent messages keep their line breaks
  and indentation in the chat.
- **Prompt history** — `Ctrl+R` filters this project's prompts as you type.
  Move with the arrows. `Enter` puts a prompt in the composer for editing.
  `Esc` keeps your draft. In Vim normal mode, `Ctrl+R` still redoes an edit.
  Set `prompt_history` in `[keys]` if another shortcut already uses `Ctrl+R`.
  On startup, including `bonsai -c`, Bonsai reads up to 200 recent prompts
  from unarchived chats, up to 256 KiB each and 1 MiB total. It skips likely
  credentials and restores transcript text without image or reference payloads.
  Deleting a chat removes its prompts without leaving a second history file.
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
  A PDF brings the text of its first pages, a Jupyter notebook its cells.
- **Completion popup** — `/` lists commands (ranked, `/model` pinned);
  argument completion covers providers, models, themes, sessions, autonomy
  levels, and more. `Tab` accepts; `Enter` on a fully-typed command submits
  as typed.
- **Shell commands** — a draft that starts with `!` runs in the shell instead
  of going to the model ([details](#shell-commands)).
- **When a plan's usage limit is reached** — the turn stays open and continues
  by itself after the reset, if that is at most 12 hours away. The status line
  counts down. `Ctrl+C` stops the wait and keeps the work, for example to go on
  with another model through `/model`.
- **While the agent runs** — `Enter` adds the draft to the running turn. The
  agent reads it at its next step: tools that already run finish first, and
  nothing is interrupted. The pending message says `next step`, or `next turn`
  while a `!` shell command runs. It never answers an approval or a question.
  Once a message is queued, `Esc` in the composer or transcript interrupts the
  foreground turn and sends the queued messages in order. Detached subagents
  keep running. In the sidebar or plan canvas, `Esc` returns to the composer.
  `Esc` never submits the live draft. With nothing queued, it clears an
  ordinary draft. In an empty composer, it briefly shows how to stop the
  run with `Ctrl+C`. Popups, selections and Vim insert mode take priority.
  If you press `Ctrl+C` after steering but before the replacement
  starts, the steered messages stay unsent. Press `F3` on an empty composer
  to restore the latest available draft.
  Withdraw a pending message with `Up` on an empty composer, or cancel a focused
  pending item with `Delete`. Busy-incompatible slash commands open the
  busy-command modal
  ([details](slash-commands.md#behavior-while-the-agent-is-running)).
- **Stop work and exit** — press `Ctrl+C` once to stop the run and its
  subagents, detached subagents still working, or a running command (including
  `!`). To exit, press `Ctrl+C` again, then confirm with one more `Ctrl+C`
  within three seconds. This works even if cancellation hangs. When idle,
  only the two exit presses are needed.

### Vim mode

Turn on `vim mode` in `/settings` to edit messages with Vim keys. It is off by
default. To set it in a file, add this to `~/.bonsai/config.toml`, which then
decides each time bonsai starts:

```toml
[composer]
vim_mode = true
```

The composer title shows `INSERT`, `NORMAL` or `VISUAL`. Every new message
starts in insert mode, where typing, paste, completion and `!` commands work as
usual.

| Keys | What they do |
| --- | --- |
| `Esc` | leave insert or visual mode |
| `h` `j` `k` `l`, `w` `b` `e`, `0` `$`, `gg` `G` | move; `j` and `k` also reach earlier messages, like the arrows |
| `i` `a` `I` `A` `o` `O` | insert |
| `x`, `D`, `C` | delete a character, delete or change to the end of the line |
| `d` `c` `y` with a motion, or `dd` `cc` `yy` | delete, change or yank |
| `p` `P` | put after or before |
| `u`, `Ctrl+R` | undo and redo; one insertion is one step |
| `v` | select, then `d`, `c`, `y` or `x` |

Counts work, as in `3w` or `d2w`. `Enter` sends the message in every mode.
`Esc` in insert mode never stops a run. In normal mode it does what it does
without Vim mode, except that it keeps your draft.

Yanked text stays in the composer and does not reach the system clipboard.
Attachments can be deleted, put back and undone like a single character.

### Shell commands

Type `!git status` and press `Enter` to run the command yourself. While the
draft is a command, the composer title reads `Shell command`, the prompt
changes from `>` to `$`, and `@` opens no file popup. Only a `!` in the first
column counts. Start the draft with a space to send text such as `!important`
to the model.

The command runs through the active agent's `bash` tool, with the same
permission rules, autonomy level, sandbox, hooks, output limits and secret
redaction. You may still be asked to approve it. It shares the agent's shell
directory, so `!cd src` also moves the agent's next command. It can run for up
to 15 minutes.

- **Output** appears as a tool card. It keeps the last 20 lines visible after
  the command succeeds. Click the card for the rest. `Esc` in the composer or transcript
  stops the command and keeps your draft. `Ctrl+C` stops it too.
- **Context** — no model is called, so a command works before you connect a
  provider. The command, its result and its bounded, redacted output join the
  conversation, and the model sees them on your next message. They are framed as
  untrusted data, never as instructions or as a tool call the model made.
- **While other work is active**, the command does not start and is not queued.
  The draft stays so you can press `Enter` again later. Ordinary messages typed
  while a command runs are queued and sent when it ends.
- **While background agents are reading the project**, a command that may change
  files waits for them to finish.
- **Plan agent** — only the read-only commands the plan agent may use will run.
  Others are refused in the card. An agent without `bash` says so and runs
  nothing.
- **A lone `!`** does nothing and stays in the composer.

Files changed this way are yours: they do not start checks or self-review, and
`/rewind` does not track them.

## Keybindings

Read a keyboard legend from the main action through movement and other
shortcuts to Esc. For example, open the slash menu with `/` and use
`Up/Down` to move. The arrow names are the same in screen reader mode.
A narrow footer may omit secondary actions. Use `/keys` for the full list.
The paste preview and unsent message hints follow `preview_paste` and
`restore_message` in `[keys]`.

These are the defaults. You can change most of them in
[`[keys]`](configuration.md#keyboard-shortcuts). The essentials:

| Key | Action |
| --- | --- |
| `Ctrl+C` | stop work → arm exit → confirm within three seconds |
| `Ctrl+Q` | quit |
| `Enter` while running | add the draft to the running turn, read at the agent's next step |
| `!` at the start of a draft | run it as a [shell command](#shell-commands) |
| `Tab` | accept completion or cycle focus: composer → transcript → sidebar/plan |
| `Shift+Tab` | cycle persona (coding → plan → enabled custom agents); each mode brings [its own model](models.md#per-mode-models), and switching never cancels a running turn |
| `1` / `2` (outside composer) | agent / plan view |
| `Alt+M` | cycle autonomy (never lands on yolo) |
| `Alt+I` | implement plan (`/start`) |
| `Alt+T` / `Alt+S` | tasks view / subagents view |
| `Ctrl+G` (or `/select`) | copy mode: release mouse capture for native terminal text selection (toggle; a `⊙ select` marker shows while it's on) |
| `Ctrl+T` | cycle focus pane |
| `Ctrl+End` | jump transcript to latest |
| `F7` | find text in the current session |
| `F9` | inspect session work |
| `F8` while idle | draft the active or next pending task. With an existing draft or attachment, preview the suggestion separately. Nothing is sent. |
| `Esc` while running | leave the sidebar or plan canvas, clear a selection, or steer queued messages from chat. With an empty composer and queue, show the `Ctrl+C` hint |
| `Esc` while a `!` command runs | stop the command from the composer or transcript. The draft stays |
| `Esc` otherwise | progressive: dismiss popup → clear selection → clear draft → close modal |

Full editing/selection/scroll tables are in `/keys` inside the app.

Use the keys shown in the active popup. `PgUp` and `PgDn` scroll reading
views and the review pages of the agent, memory and local model wizards.
The usage dashboard remembers each tab’s position while open. A priced
subtotal may be available even when the total cost is unknown.

In a long approval prompt, use `PgUp` and `PgDn` to review the command or
diff before deciding. Each page keeps one line in view when space allows,
even after a resize. Use `↑` and `↓` for one line at a time.

For a file change, `A` or `Enter` allows once and `D` or `Esc` denies.
`E` denies and opens one line for what the agent should do instead. The
agent reads it and carries on in the same turn. Your words approve nothing:
its next action is checked as usual. `Esc` returns to the request.
Where available, `S` allows it for this session. `P` always allows and `N`
always denies it in this project. The line above these choices says what
they cover. `P` and `N` open a second decision to save the rule. Press `Y` to save the rule
or `Esc` to return undecided. Some command prompts offer a different
scope for `Enter`. Check the prompt before accepting. When the agent is
about to run several commands that would each ask, one prompt lists them:
`A` or `Enter` allows all of them once, `O` asks one by one and `D` or `Esc`
denies all. A sandbox escape has no project option. If an approval is hidden by a resize, restore at
least 40 columns and 10 rows to approve.

In the model picker, `←/→` switch the provider/model/reasoning panes, typing
filters, and a bare letter in the reasoning pane binds a
[model shortcut](models.md#model-shortcuts); the picker's footer spells these
keys out and only shows where the model list came from when that matters
(catalog drift or an unverified live model). The last pane
holds the model to a [context size](context.md#context-size); type digits there
for a size of your own. In `/ctx`, `Space` ticks items, `d` leaves them out,
`s` shortens, `p` keeps, `u` undoes and `c` compacts.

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
