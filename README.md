# bonsai

A fast, extensible coding agent built in Rust. Bonsai can inspect,
edit, run, debug, verify, and review software from an interactive TUI, browser,
desktop app, or headless command.

[Install Bonsai Desktop](#install-bonsai-desktop) · [Install the CLI](#install-the-cli-only) · [Browser UI](#run-the-browser-ui) · [Develop from source](#development)

![bonsai diagnosing a failing test, editing the code, and re-running the tests](.github/assets/task-flow.gif)

> [!WARNING]
> Bonsai is pre-1.0 software. It can modify files, execute commands, and call
> external services. Use version control, review changes, and keep backups.

## Features

- **Terminal-first workflow** — coding, planning, and read-only review agents in
  one responsive TUI.
- **From issue to pull request** — start from a GitHub issue, commit with
  `/finish`, open a draft with `/pr`, and review or recheck a finished change.
  Nothing is pushed or posted without your confirmation.
- **Parallel agents** — subagents research side by side, and tasks that write
  each get a worktree of their own. `/batch` (experimental) splits a goal into
  such tasks and combines the results.
- **Durable goals** — `/goal <objective>` records an objective and its lifecycle
  in SQLite, so long runs can be paused, resumed, replaced, or cleared, and
  completion needs evidence from the run.
- **Broad model support** — OpenAI, Codex, Anthropic, Google Gemini, DeepSeek,
  xAI, Mistral, OpenCode, MiniMax, Z.AI, Moonshot/Kimi, Qwen, MiMo, Tencent,
  Meta, OpenRouter, and compatible endpoints.
- **Real coding tools** — structured file edits, shell and PTY execution, web
  access, todos, plans, and background tasks, with a deliberately small tool
  surface.
- **Language intelligence** — built-in symbol search for Rust, TypeScript,
  JavaScript, Python, and Go, plus managed language-server diagnostics.
- **Safe execution** — configurable autonomy, permissions, command
  classification, sandboxing, recovery worktrees, hooks, and verification.
- **Extensible by configuration** — custom agents, subagents, skills, themes,
  providers, models, MCP servers, hooks, and project memory.
- **Headless automation** — text, JSON, and streaming JSON output for scripts
  and CI.
- **Bonsai Desktop and browser UI** — supervise parallel agents, approve
  actions, review worktree changes, and work with plans from one interface.
- **Local server API (preview)** — `bonsai serve` exposes the same engine over
  authenticated loopback HTTP + Server-Sent Events for custom UIs, with scoped
  tokens, approvals, artifacts, and live goal state.
- **Editor integration (preview)** — `bonsai acp` speaks the Agent Client
  Protocol, so Zed (and VS Code via the ACP Client extension) can run bonsai
  threads with diffs, permission prompts, history, and model/autonomy pickers.

## Install

[Download Bonsai](https://bonsaicode.ai/#install) for macOS or Linux.
Each installer includes the local agent. You can install, update and remove
either interface independently. Both use the same project history, provider
connections and workspace trust settings.

| Choose | Start with | Debian or Ubuntu package |
| --- | --- | --- |
| [Bonsai Desktop](#install-bonsai-desktop) | Open **Bonsai** and choose a folder | `bonsai-desktop` |
| [Bonsai CLI](#install-the-cli-only) | Run `bonsai` in a terminal or `bonsai web` to open a browser | `bonsai-cli` |

If the clone and build tools already live on a Linux host, try the
[SSH terminal pilot](docs/ssh-workspace.md).

For managed updates, use [Homebrew](docs/getting-started.md#homebrew)
or [add the Bonsai APT repository](docs/apt.md) on Debian and Ubuntu.

### Install Bonsai Desktop

**One app includes the UI and local agent.** Open **Bonsai**, choose a
folder, [review workspace trust](docs/desktop.md#workspace-trust) and
connect a provider. The agent runs in the background for that
project and stops when you quit. No terminal setup or separate CLI required.

**Homebrew on macOS 13 or later**

```sh
brew install --cask strozynskiw/bonsai/bonsai-desktop
```

For a graphical install, choose your platform on the
[Desktop download page](https://bonsaicode.ai/#desktop) or look for
`bonsai-desktop-` under **Assets** in
[GitHub Releases](https://github.com/strozynskiw/bonsai/releases).
The Homebrew cask and DMG contain the same app. Gatekeeper may block
releases without Apple notarization. Check the release notes before installing.
You can also [build Desktop from source](#build-desktop-from-source).

| Platform | Installer suffix | Install |
| --- | --- | --- |
| macOS 13+ on Apple Silicon or Intel | `aarch64-apple-darwin.dmg` or `x86_64-apple-darwin.dmg` | Open the disk image, drag **Bonsai** to Applications and launch it |
| Debian or Ubuntu on x86-64 or ARM64 | `x86_64-unknown-linux-gnu.deb` or `aarch64-unknown-linux-gnu.deb` | Open the package with your software installer, then launch **Bonsai** from the app menu |

See the [desktop guide](docs/desktop.md#install) for verification, Linux
dependencies and [updates](docs/desktop.md#update). To use the terminal,
browser, editors or automation, install the CLI separately.

<a id="installer"></a>

### Install the CLI only

The single `bonsai` executable runs the agent directly. It needs no Desktop
app, GUI dependencies or background service.

**Homebrew on macOS or Linux**

```sh
brew install strozynskiw/bonsai/bonsai
```

**Standalone installer** — verifies the latest published CLI release,
including prereleases, and installs `bonsai` in `~/.local/bin` by default.

```sh
curl -fsSL https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh | sh
```

Open a new terminal in your project and run `bonsai` or [`bonsai web`](#run-the-browser-ui).
For version pinning and updates, see [Getting started](docs/getting-started.md).

### From source

Requires a recent stable Rust toolchain:

```sh
cargo install --git https://github.com/strozynskiw/bonsai.git --locked bonsai
```

## UI

Bonsai runs the agent locally. The desktop app and browser show the same
chat, code review and Mission control for the project you open.

| I want to… | Start here |
| --- | --- |
| Try Bonsai in my browser | [Install the CLI](#install-the-cli-only), then run [`bonsai web`](#run-the-browser-ui) in your project |
| Use Desktop | [Install Bonsai Desktop](#install-bonsai-desktop), then launch **Bonsai** |
| Open the installed app from a terminal | With the optional CLI, run `bonsai ui` in your project |
| Run an optimized build without installing | Run [`cargo run --release ui`](#build-and-run-the-optimized-gui-without-installing) in the Bonsai checkout |
| Change the UI and test it | [Run a development build](#development) in the Bonsai checkout |

### Your first session

1. Launch **Bonsai** and choose a project, or run `bonsai ui` or `bonsai web`
   from the project directory. In Desktop, choose **Keep restricted** if
   you're unsure about the folder, then connect a provider. You can change
   trust in **Settings → Project → Manage workspace trust…**. In the
   browser, connect through **Settings → Providers**.
2. Click **+** beside the project to open a new chat. Type a task such
   as “Add a test for empty input and run it” and press **Enter**.
   **Shift+Enter** inserts a line break.
3. [Send follow-ups](#working-in-chat) with **Enter** or the arrow button.
   Check **Needs you** for questions and approvals.
4. On an edit, choose **Open diff** or select a line number to
   [leave a review comment](#reviewing-changes). Choose **Ask** for a
   read-only question or **Fix** to request a change. Save the comment,
   then send it to the current agent. Follow the reply in chat and use
   the file and line link to reopen the diff.

### Run the browser UI

With the [CLI](#install-the-cli-only) installed, run this
from your project directory. The desktop app is optional.

```sh
cd /path/to/your-project
bonsai web
```

Bonsai opens your browser with a one-time sign-in link. Keep the terminal
open and press `Ctrl+C` to stop the server. If the browser can't open, or
you used `bonsai web --no-open`, the terminal shows the link instead. It
works once, within two minutes. After that, open the printed **Browser UI**
address and paste the token from the file named in the terminal. Reloading the
page keeps you signed in while the server runs. A new tab asks for the token.
The browser never stores the token itself, only a code for the next reload
that works once.
[Start your first agent](#your-first-session).

### Build Desktop from source

This builds the app with its own local agent and leaves any installed CLI
alone. Install Git, Python 3, [stable Rust and Cargo](https://rustup.rs/)
(Rust 1.98+), and the platform tools below. No Node.js or npm step is needed.

On **macOS**, install the Xcode Command Line Tools if needed.

```sh
xcode-select --install
```

On **Debian or Ubuntu Linux**, install the build tools and GUI libraries.
Run the desktop app in an X11 or Wayland session. See the
[Linux guide](docs/desktop.md#linux-prerequisites) for distribution details.

```sh
sudo apt update
sudo apt install build-essential git pkg-config curl wget file libxdo-dev \
  libssl-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev patchelf
```

If you already have a Bonsai checkout, run just the last command from its root.

```sh
git clone https://github.com/strozynskiw/bonsai.git
cd bonsai
scripts/desktop.sh install
```

Open **Bonsai** from Applications on macOS or the app menu on Linux.
See [build locations and native packaging](docs/desktop.md#build-from-source).
The macOS build installs the pinned Tauri CLI if needed.

### Build and run the optimized GUI without installing

Install the [build prerequisites](#build-desktop-from-source).
From the Bonsai checkout, build and launch both executables in one step.
The app offers provider setup when needed.

```sh
cargo run --release ui
```

This opens the checkout itself in the desktop app. It runs until you quit
or press `Ctrl+C`. Use `cargo run --release web` for the browser. To work
in another folder during development, use
`scripts/desktop.sh dev --fast /path/to/your-project` or
`scripts/desktop.sh web --fast /path/to/your-project`.
See [Development](#development) for debug builds and checks.

### Update Bonsai Desktop

Finish any active tasks and quit the app. [Update Desktop](docs/desktop.md#update)
to replace the UI and private agent together. Updating the optional CLI has
no effect on the version used by Desktop.

### Switch projects on desktop

Bonsai opens your last chat and restores the projects you left open. The
sidebar groups agents by project, including earlier chats from the CLI.
Search by project or agent name, expand a folder, or select a chat to
continue it in the same window. Switching keeps unsent drafts in place.

Click the project name in the top bar and type to filter open and saved projects. Hover over
a project name for details. Chats in other open projects show **Needs you**,
**Running** or **Queued** beside their titles. In wide windows you can drag
the sidebar edge, or focus it and use the arrow keys to resize. Double-click
the edge to reset its width.

- **Add folder…** opens another repository. You can also press **⌘O** on
  Mac or **Ctrl+O** on Linux, or run `bonsai ui` in the other repository.
- **Mission Control** shows agents across open projects. Choose **This
  project** to narrow the list. Use the project picker beside **bonsai**
  to switch projects.
- **Close this project…** in the picker stops that project's server and
  removes it from the next launch. Saved chats stay in the sidebar.
  Quitting stops all open servers.

The browser UI stays scoped to the folder where you ran `bonsai web`.
See [how project history works](docs/desktop.md#switch-projects).

### New chats and project history

Click **+** beside any project, even when collapsed. Choose Code or Plan,
workspace isolation and approvals in the chat. Click the model to filter by
provider or model name. Use the arrow keys and Enter to choose a result.
The session is created when you send the first message.

Choose **⋯ → Delete chats** in the sidebar. Search by title, model or
`#number`. Tick individual chats by title and date, or explicitly choose
**All project history**. Check the count, then review the deletion.
**Cancel** keeps every chat.
In the TUI, run `/sessions` and press **/** to filter by title, model or
`#ID`. Press **Tab** to switch between Recent and Archived, **a** to
[archive or restore](docs/sessions.md#browse-and-archive), or **Enter** to resume.

Press **p** in `/sessions` to browse projects. Press **Enter**
to inspect a project's sessions, **d** on a project or session to review
deletion, then **y** to confirm or **Esc** to cancel.

Deleting history permanently removes transcripts and session data. Project
files, saved plans and settings stay. Stop live agents, remove queued starts
and resolve unfinished worktrees first. Run `/new` to leave a current TUI task.

### Using Mission control

Open **Mission Control** from the sidebar, tap the leaf in the top bar or
press **G then M**. Choose **List** to inspect one agent or **Board** to
compare several. In List, turn on **Timeline** to see when tasks overlapped.

Answer prompts in **Needs you**.
Completed worktrees appear under **Review next**. Open **Review changes** to
inspect the patch and checks, then **Finish** it: one commit under your name, on a new
or the current branch. **Commit and open PR** shows the exact destination and pushes
only when you confirm. If your project changed the same lines meanwhile, choose
**Resolve conflicts** first. Applying without a commit and discarding are under **More**.

Use **Filter agents** to find sessions by name, task or model, including
older sessions. Press **Esc** to clear the filter.

**Paused · blocked** includes failed and interrupted runs. On a phone,
look under **Recent** for the same status. Finished worktrees stay visible
until you merge, keep or discard them.

Open **Inbox** to work through requests, issues and completed runs. The
desktop includes open projects and the latest saved results from closed
projects. **Respond** opens the waiting card in its own project. Prompt text
and decisions stay there. **Mark reviewed** hides a result in this window
until you restore it under **Reviewed** or the agent finishes new work.

Use **⌘K** or **Ctrl+K** to find agents by project, name or session number,
jump to a settings page or run an action.

The **Inbox** badge counts approvals and questions across open projects.
Open it from any page and press **Esc** to return without losing your draft
or scroll position. Select a session name to see the prompt in chat. Outside a text field,
press `[` or `]` to move between requests, including from Review, Plan or
Settings. Tab to a decision and press Enter to confirm it.
When **Allow once** is available, look under **More options** for matching,
session or project rules offered by that request.

For questions marked **Choose one to reply**, selecting an option sends it
immediately. For multi-select questions, choose one or more options, then
click **Answer**. You can switch between the inbox and chat without losing
your selections. Unsent choices stay in that window until you reload it or
the question closes. **Dismiss** closes the question without an answer.

Turn on **Settings → Notifications → Desktop alerts** to choose which events
notify you. Use **Send test alert** to check delivery without starting a run.
If all four events are off, only the test can notify you.

In the desktop app, press **⌘⇧J** on macOS or **Ctrl+Shift+J** on
Linux to open a waiting session, even with alerts off. See **Settings →
Shortcuts** or the [notifications and shortcuts guide](docs/desktop.md#notifications-and-shortcuts).

### Working in chat

Outside a text field, press **G then S** to focus **Filter sessions** in
chat or **Filter agents** in Mission control. Search by title, task, model
or session number (for example, `#7`). Use ↑ and ↓ to browse
matches, Enter to open one, or Esc to clear the filter. Press **J** or
**K** outside text fields to switch to the next or previous matching chat,
including older sessions. **G then M** returns to Mission control.

The sidebar shows three recent chats per project and keeps active, queued
and waiting sessions in view. Select **Show older** to see the rest.
Click the workspace name to collapse the list. Searching reveals matching
sessions even when the workspace is collapsed.

**Search chats** also looks inside the messages of this project. The matching
line appears under the chat title; select it to open the chat at that message.
Thinking and tool output are left out, and credentials are masked.

Use **All**, **Needs you** or **Running** above the tree to narrow navigation.
Search and keyboard stepping use the same filtered results. **Running** excludes
sessions waiting for an answer; queued and idle sessions remain in **All**.
On desktop, live-work filters cover open projects, while saved history stays
available in **All** and in the project picker. Filtering does not open a project
or change the current conversation or draft.

For a wider conversation, select **Focus mode** in the top bar or search
for it in the command palette. Press `⌘\` on macOS or `Ctrl+\` on Linux to
toggle it without leaving a draft. The header shows progress and cost.
Open **Show sessions** or **Show run context** for a side panel, then
press **Esc** to close it. Focus mode stays on when you switch chats in
that window. Small screens already use this single-column layout.

**Reply to resume** means you’re reading a saved chat. You can scroll,
search and review edits without using an agent slot. Send a message to
resume the session. If the checkout is busy, Bonsai explains your options.

Scroll up to read earlier messages. Bonsai loads older pages as you approach
the top. You can also use **Show earlier messages** or retry a failed page
there. New replies wait below while you read. Select **Jump to latest**
above the message box to follow the conversation again. On short screens,
close **Find in chat** to see this button.

Choose **Find in chat** or press **⌘F** on macOS or **Ctrl+F** on Linux.
Search starts with the latest match in loaded messages, code and edit
previews. Turn on **Tool output** to include retained logs and file reads.
Use **Load earlier** to include another page of the conversation. **Enter**
moves to the next match, **Shift+Enter** goes back and **Esc** closes
search. Open a diff and return to the same chat to continue from your
current match. Switching chats clears the search. Searches stay in this
window and never go to the agent.

On a phone, **Copy** and **Quote** sit beside the reply heading. Tap the
context meter for **Changes**, **Activity**, **Checks** and **Context**.
Before usage is measured, the meter can show the model’s window size.
Use the sessions button to get back to Mission Control.

Code blocks open with **Wrap lines** on at widths up to 600 px. Toggle it
on a single block to switch between wrapping and scrolling. Your choice
survives the rest of the streamed reply. Swipe across wide tables to see
more columns.

Choose **Copy code** to copy just the snippet, including indentation and
original line breaks.
**Copied so far** means the code block was still open when you copied it.
Copy again after the reply finishes to include any remaining lines.
If the browser blocks clipboard access, Bonsai selects the
code so you can press **⌘C** or **Ctrl+C**.

Open a summary such as **Read 2 files, searched 2 patterns** to see each
file and search. Select a row to inspect its output. **Untrusted** marks
external content, and opening that row shows its source. Failed, skipped
and interrupted calls appear separately.

Consecutive successful edits fold into file rows. Expand a file to read its
preview, or choose **Open diff** to review and comment on the full change.
Use **Quote** beside a reply to add the selected sentence, or the whole reply,
to your draft. Previous and Next beside your requests move through the conversation.

Press **Enter** to send, or **Shift+Enter** for a new line. **⌘Enter** and
**Ctrl+Enter** also send. Choose Code or Plan, model and approval level
below your message.

**Queue a reply.** While an agent works, press **Enter** or choose **Queue**.
Up to ten replies wait above the composer. Use **Edit**, the arrows or
**Remove** to change the queue. Editing pauses delivery until Save or Cancel.
Choose **Stop & send** to interrupt the current run after confirmation and
send that reply first. Use **Send now** when idle.
Each reply starts a new turn after the previous turn succeeds,
even if you switch chats. Stopping a run or a failed delivery pauses the queue.
Check the transcript before resending. Queued replies live in this window
and are lost on reload or close.

During an active goal, messages instead steer the current run at the next
model boundary. While typing, you can still stop from the command palette or
the keyboard shortcut below.

When a run records checks, expand its verification status in chat or
Review. You can see the commands, results, exit codes, retries and any
recorded reason for stopping. **View output** opens the matching terminal
log in chat when Bonsai can identify it in the loaded conversation.
Opening a log never reruns a command. **Verified** requires every check
to pass against the delivered workspace.

When nothing was checked, or a check failed, select **Run checks** on the
result or in Review. Bonsai runs the project's own test command, or its build
if it finds no tests, without a model call and under the chat's permissions.
If a check fails, **Fix** asks the agent to repair it. You can also
type `/test` or `/build`, or find both in the command palette.

To stop a run, select **Stop**, press **⌘.** on macOS or **Ctrl+.** on
Linux, or choose **Stop the run** in the command palette. If a file change
is in progress, choose **Stop run** to confirm or press **Esc** to keep
the agent running. Stopping leaves any changes already made in place.
An interrupted conversation shows the last request and recorded progress.
Choose **Resume** to continue from that work in a new turn.

Type `/` at the start of a chat message to see available commands. For
example, `/model` opens the model picker and `/plan` opens the plan canvas.
Use ↑ and ↓ to choose, then Enter to open, or click a row. Esc dismisses
the list and keeps your text. To send the command as text,
use **Send**, **⌘Enter** or **Ctrl+Enter**. Open the full command palette from
anywhere with **⌘K** or **Ctrl+K**. Search by command, provider, model,
session title or session number (for example, `#7`). Use **Page Up** and
**Page Down** or the arrows at the bottom to browse long lists.

Provider connections are available in **Settings → Providers** in both desktop and browser, or through `/authorize` in chat and the command palette. Newly connected models appear immediately; running agents keep their current model. Codex imports an existing CLI login on the machine running Bonsai.

When an agent needs a decision, search for **Open inbox** or type
`/inbox` in chat. This focuses the first waiting request in Mission
control. You can read it before choosing an answer.

Type `@` and part of a filename in chat to search the current session’s
checkout. Choose a result with ↑ or ↓ and Enter, or click it. For example,
`@{docs/Task notes.md}` points to a file with spaces in its name.
**Send** shares the referenced text with the model. Suggestions require
a trusted workspace and skip hidden files, ignored files and symlinks.

In a chat, use **Attach**, paste a screenshot, or drop images onto the
composer. PNG, JPEG and WebP are supported with a vision model: up to four
static images, 5 MiB each and 10 MiB per message. Click a sent thumbnail to
open the original.

**Resume a draft.** Switch chats or open Mission control without losing
your text, selection or attachments. Look for **Draft** in the sidebar
or type `draft` in the session filter or command palette. Older chats with
drafts stay visible. The filter matches the label, never the unsent text.

Drafts live in this window’s memory. Reloading or closing it clears them.
Bonsai asks the browser to warn you first, but some browsers and desktop
windows may skip the warning.

### Reviewing changes

Choose **Review changes** below a chat reply to see that run’s report
and jump to its last recorded edit. **Open diff** on an edit takes you
directly to that change. The file list covers the whole session or the
current isolated worktree.

In **Selected run**, expand the file count to see the paths Bonsai
recorded, including changes without a line-by-line diff. **View in chat**
returns to that result. Opening Review from the run context or command
palette shows the **Last finished run**. Use **Finished runs** to switch
to an earlier result. Choose **Show earlier messages** to load more.

If a follow-up ran no checks, open **Checks** from the context meter to
see the last results, when they ran and any later edits recorded in the
chat. This history cannot detect outside edits. Run the checks again to
verify the files on disk.

To comment directly from chat, select a line number in the edit preview.
Long lines wrap to fit the preview and keep their original line number.
You can also Tab from **Open diff** to the line numbers, move with ↑ or ↓
and press Enter. Review opens the editor on that line and restores any
unfinished comment for that excerpt. If the selected lines change, your
original comment stays with the old code under **Earlier diff**. Select
the revised line to start a separate comment. You can return to either
draft from **Comments**.

After a reconnect, Bonsai matches new comments to the recorded edit and
checks the selected lines. If the edit is missing or ambiguous, the
comment stays under **Earlier diff** with its original excerpt. Older
comments without an edit identifier can also appear there.

Choose **Split** to compare old and new lines side by side or **Unified**
to see them together. Bonsai remembers your choice for this site when
local storage is available. Narrow screens use a single column. Switch
between **Files**, **Diff** and **Comments & report** in the Review header.
The Comments panel also contains the completion report and, for an
isolated worktree, the merge controls.

Missing a file or a reply in a long chat? Open **Review changes** from
the run context or **Open review** from the command palette. In **Files**,
choose **Show earlier messages** to load another page of chat history.
Repeat until you find the edit or the button disappears. Isolated worktree
diffs already cover the whole worktree, even when older chat is unloaded.

Press **Tab** to enter an edit, then **↑** or **↓** to move between rows
and **Home** or **End** to jump to its first or last line. In Split view,
use **←** and **→** to switch between the old and new sides of a change.
Press **Enter** to comment or **Tab** to move on to the next control.

Use **Filter files** to search the full path. **Enter** opens the first
matching text diff and **Esc** clears the filter. Move between file previews
with **J** (next), **K** (previous) or the arrows beside the file number.
These shortcuts and **Next unviewed** stay within the filtered results.
Opening **Review changes** from the run context reopens the last file
you read in that session. Each file keeps its scroll position until its diff
changes or you reload the window. Links to specific files and comments
still take you directly there.

Toggle **Viewed** to track your progress in this window. A check beside
the filename means you marked that diff as viewed. A new edit to the file
clears the mark. The count includes only files with a loaded preview.
If you load an earlier page, unchanged diffs regain their check marks
and scroll positions. Viewing a diff leaves comments, permissions and
files unchanged. Reloading the window resets the marks.

Select a line to comment. Shift-click a later line to extend the
selection, or choose the last line in the **through** menu. The range stays
on the same side of the diff and within the current block.
Choose **Ask** for a question, **Fix** to
request a change, or **Note** for a private reminder. **⌘Enter** on macOS
or **Ctrl+Enter** on Linux saves the comment locally. **Esc** in the
editor returns to the diff and keeps unfinished text. **Cancel** discards
the edit. Switch files or sessions freely and use
**Continue editing** in Comments to return to unfinished text. Save it
before reloading or closing the window. Bonsai asks the browser to warn
you if any session still has unsaved edits. Some browsers and desktop
windows can close without showing a warning.

If you see **Review not saved**, keep the window open. Check that the
site can store data and has space available, then choose **Retry save**
in that session’s Review header. This saves the local copy, including
any decisions or send receipts. It never sends a request to the agent.

Use **Ask read-only** to ask about the selected lines. The current agent
can inspect code for this reply, with editing, shell and delegation tools
turned off. The next ordinary chat message uses the session’s usual tools.

Choose **Add to review** to collect comments across files. Open
**Review & send** to check the file, line range and text of each draft.
Uncheck any you want to keep for later, or choose **Questions only** or
**Fixes only** in a mixed review. A selection of questions alone uses
read-only mode. Private notes and unfinished edits stay out of the list.

Use **Send now** for one fix or **Send review** for a selection with fixes.
In the current chat, the agent can edit only files
marked **Fix** for that reply and its retries. The limit covers whole files,
including lines outside the selection. Normal approvals still apply.
Shell commands and delegation are disabled for the reply. To run tests,
ask in a regular chat message afterward.

**Send to a new coding agent** hands the selection to an agent with normal
permissions, without the file limits or read-only mode described above.
You can edit or delete a saved comment until you send it. **Undo delete**
restores the last deleted comment in that session until you reload.
Private notes, drafts, and your acceptance or resolution decisions stay
local to the current site, including its port.

New **Ask** and **Fix** requests sent to the current agent travel with
the saved chat. Reopen the session in another browser or after a restart
to follow the links back to the original edits. In a long chat, load
earlier messages to bring older edits into view. Requests sent before
this update still need the original browser and port for their links.

After you send a request to the current agent, chat opens at the latest
message and keeps your unsent chat draft. Follow the reply there and
answer any permission prompts. Select the file and line
beside **Ask** or **Fix** to revisit the comment. Expand **Questions and
selected lines** for a read-only request or **Fixes and selected lines**
for a batch with fixes. If the agent edits the same file again, use
**Open diff** on the new edit to jump to that revision. Isolated worktrees
show the combined changes against their starting point.

When a file has several recorded edits, use the **edits** menu beside
its name in Review to jump to one. Each entry shows the lines added and
removed in that edit. The latest entry appears last.

If the file changed after a review reply, **Edited again · View latest**
in chat and Review opens the newest recorded diff for that file. **Compare**
still shows only the edits from the original reply. These links use the
loaded session history. Changes made outside Bonsai may be missing.

While the agent works, Review shows progress on the comments sent in
that run. **View approval** or **View question** takes you to the waiting
prompt in chat. You still decide how to answer. Use **Add to review** to
save more comments and send them once the agent is idle.

If a run stops early, the comment stays open. Choose **View run result**
to see what happened in chat. Check any edits already made before
retrying. A reply without a recorded diff gets a separate notice.

After a completed review reply, expand **Review** below the run result
in chat. Select a comment to jump to its original lines. **Diff recorded**
means the agent edited that file during the reply. Expand **Compare** in
chat or Review to check the original lines against the edits to that file.
Several comments can share a diff. Check each request separately.

Choose **Accept fix** below the comparison when the change meets that
request. This option requires a complete recorded diff with line changes
and no later recorded edit to the file. **Resolve** closes a comment
without accepting a fix. **Reopen** clears either decision. These actions
only update your local review status. They leave files, Git and verification
results unchanged.

For an isolated worktree, choose **Check in Review** from the chat
comparison. Bonsai checks the file against the main checkout again when
you choose **Accept fix**. A conflict keeps that request open. After
resolving it, choose **Recheck**, then inspect the comparison again.
**Merge** is a separate action and requires all conflicts to be clear;
**Resolve conflicts** settles them [side by side](docs/recovery.md#resolve-conflicts).

To ask about the **original lines**, choose **Reply** beside the open
comment. The editor starts in **Ask** mode.

To request a change to **the agent’s edit**, expand **Compare** in chat or
Review and select a line number in the recorded edit. You can also use
↑ and ↓ to move between lines and edits, then press Enter. This opens a
separate **Fix** comment on that revision. The original comment stays open.
If you already have a draft on the selected line, Bonsai restores it.
You can change the intent before sending.

In Review, press **N** for the next unresolved request or **P** for the
previous one, or use the arrows beside **unresolved**. Navigation wraps
across files in comment order, skipping drafts, notes and resolved requests.
With one request left, choose **1 unresolved** to jump to it.

A completed request can show the agent’s reply and a preview of its
last edit to that file. Expand **Compare** under a Fix to see the original
lines and all recorded edits to the file during that reply, in order.
The agent may also have changed other lines in the same file.
When checks are recorded, expand the
verification summary under the fix to see each check and its result
from that run. Comments sent together share one reply. Use **View in chat**
to see the full exchange. These links rely on a unique request in the
loaded chat. Older messages may need to load first.

**Reply** is also available in Review. Expand **Resolved** at the end of
the comments list to revisit a closed thread.

### Forking and rewinding sessions

To explore another approach, choose **Fork…** in the chat context or
**Review**, or search for **Fork session** in the command palette. Pick a
message and click **Create fork**. The new chat keeps everything before that
message and opens in **Ask** mode. **Open parent** takes you back.

Forks require an idle session in a trusted Git project on macOS or Linux.
The new worktree copies the **current project checkout**, including local
changes. It excludes unmerged changes in other worktrees. Choosing an older
message changes how much conversation you copy, without rolling back files.
In the terminal, use [`/fork`](docs/sessions.md#fork-a-session).

To undo a turn, open **Rewind…** in **Review**, the chat's run context, or
the command palette. Choose a saved message to return to the point just
before it, then choose **Conversation**, **Files**, or **Files and conversation**.
Stop foreground and background work first. File restoration checks for conflicts
and keeps unrelated edits; usage, goals, plans and todos stay unchanged. If
the result cannot be confirmed, use **Check rewind result** to check the
same request before continuing. Checkpoint rewind is available on macOS and
Linux.

While a plan is drafting, **Planner chat** shows the files being read and
the most recently updated section or phase. In **Board** or **Graph**,
choose **Hide planner chat** in **Plan options** to make more room.
**Show planner chat** restores your unsent message. Choose **Plan options**
→ **Save** to keep a revision or **Start coding** to begin implementing it.

In the plan document, **In progress** jumps to work already underway.
When no unblocked task is in progress, **Next ready** takes you to the
first unfinished task whose prerequisites are complete. Select a task
number under **Waiting on** or **After** to find that prerequisite in the
current view. These links also work in Board, Graph and saved plans.

Open **Saved plans** from the sidebar to browse the current project's plans.
Use **Back** in Saved plans or Settings to return to your work. A draft
stays in the original chat while you browse.

In **Settings → Appearance**, choose **System**, **Light**, or **Dark**.
Use **Text size** to enlarge messages, code and controls together. **Density**
adjusts spacing separately. These choices are saved locally for this UI address.

## Get started

Launch Bonsai inside a version-controlled project:

```sh
cd your-project
bonsai
```

Connect a provider when asked. After setup the terminal welcome screen lists
`/sessions` to resume work, `/work` to see tasks and `/changes` to inspect edits.
You can also type a new task directly.

```text
Find the cause of the failing authentication test, fix it, and run the
relevant checks.
```

Use `Shift+Tab` to switch between coding and planning. Use `Tab` to move
focus or accept a completion. Common commands include
`/model`, `/review`, `/test`, `/settings`, `/resume`, and `/help`.

Use `/goal <objective>` for a persistent objective. While it runs, press Enter
to send follow-up questions or steering at the next model boundary; the goal
stays in context. The header shows the goal's state and cumulative runtime
across runs. `/goal pause` and `/goal resume` control pursuit; paused time is
excluded from the timer.

## Examples

Run one non-interactive task:

```sh
bonsai -p "summarize this repository"
```

Refresh model metadata and listings for all authorized providers without
running inference:

```sh
bonsai model-catalog refresh
```

Return structured output:

```sh
bonsai -p "run the tests and report failures" --output-format json
```

Resume the latest session, or list them and pick one:

```sh
bonsai -c
bonsai sessions
bonsai -c 52
```

Start on a GitHub issue in a worktree of its own (needs the
[GitHub CLI](https://cli.github.com) signed in):

```sh
bonsai work issue 30
```

Review a pull request. Findings are checked against the code, and nothing is
posted until you confirm ([how it works](docs/sessions.md#review-a-pull-request)):

```sh
bonsai review --pr 12
```

Run the checks of a finished change again on a clean copy of its commit
([what the report shows](docs/sessions.md#check-a-finished-change-again)):

```sh
bonsai recheck --all
```

Delegate a task from another agent and get one small JSON object back.
Run `bonsai help print` for the managed options.

```sh
bonsai -p "delete the import code" --yolo --report brief \
  --scope 'src/import/**' --verify "cargo check" --verify-retries 2 --blocker-exit
```

Use a specific model for one headless run:

```sh
bonsai -p "review the current changes" --model anthropic:anthropic/claude-sonnet-4-6
```

## Screenshots

| First run | `/model` — provider, model, reasoning |
| --- | --- |
| ![first-run provider setup with a one-key skip option](.github/assets/screenshot-onboarding.png) | ![the model picker with provider, model, and reasoning panes](.github/assets/screenshot-models.png) |

`/settings` groups related controls, with budgets and session alerts collapsed
until needed:

![grouped settings with theme under Appearance](.github/assets/screenshot-settings.png)

`Shift+Tab` switches to the planning agent. It explores the repository, asks
before it commits to an approach, and drafts the plan on a canvas. Below 96
columns, use `Tab` to move between the composer, chat and canvas.

| Plan canvas | The planner asking a design question |
| --- | --- |
| ![the planning agent's plan canvas, with sections drafted from the codebase](.github/assets/screenshot-plan.png) | ![the planner asking a clarifying question with three options](.github/assets/screenshot-plan-question.png) |

## Documentation

Full guides and reference documentation are at
**[docs.bonsaicode.ai](https://docs.bonsaicode.ai)**.

- [Getting started](https://docs.bonsaicode.ai/getting-started.html)
- [Best practices](https://bonsaicode.ai/#best-practices)
- [Agents and parallel work](https://docs.bonsaicode.ai/agents.html)
- [Desktop and browser UI](https://docs.bonsaicode.ai/desktop.html)
- [APT packages for Debian and Ubuntu](https://docs.bonsaicode.ai/apt.html)
- [Providers and models](https://docs.bonsaicode.ai/providers.html)
- [Configuration](https://docs.bonsaicode.ai/configuration.html)
- [Tools and language intelligence](https://docs.bonsaicode.ai/tools.html)
- [Safety and permissions](https://docs.bonsaicode.ai/security.html)
- [Headless mode](https://docs.bonsaicode.ai/headless.html)
- [Editors (ACP)](https://docs.bonsaicode.ai/acp.html)
- [External ACP reviews with Goose](docs/external-review.md#review-with-goose)
- [Development](https://docs.bonsaicode.ai/development.html)

The documentation source also lives in [`docs/`](docs/README.md).

## Development

### Run and edit the UI

Use a recent stable Rust toolchain (1.98+), Git and a C compiler/linker.
For the desktop app, also install the [native prerequisites](#build-desktop-from-source).
The browser is the quickest way to iterate on the shared UI. Cargo bundles
the assets in every profile, so launching either UI needs no npm step.

```sh
git clone https://github.com/strozynskiw/bonsai.git
cd bonsai
cargo run --locked            # first run only: configure a provider, then /quit
cargo run --locked -- web     # start a local server and open the browser
```

Stop the server with **Ctrl+C**. Edit the HTML, CSS or JavaScript in
[`src/server/ui/assets/`](src/server/ui/assets/), then run the same
command again. Refreshing alone keeps the previous build. For native
window, notification and shortcut changes, edit [`desktop/src/`](desktop/src/)
and restart the desktop command.

| Run from the checkout | Command |
| --- | --- |
| Debug desktop app and matching CLI | `cargo run --locked -- ui` |
| Debug browser UI | `cargo run --locked -- web` |
| Optimized desktop app and CLI | `cargo run --release --locked -- ui` |
| Optimized browser UI | `cargo run --release --locked -- web` |

These commands use the Bonsai checkout as the workspace. To test another
project, choose one of the following commands. Omit `--fast` for a debug
build. The fast profile uses incremental compilation with optimizations.

```sh
scripts/desktop.sh web --fast /path/to/your-project
scripts/desktop.sh dev --fast /path/to/your-project
```

Run the [checks](#checks) before submitting changes. To use your build
outside the checkout, [install Desktop](#build-desktop-from-source).

### Install the development CLI only

Install an optimized development CLI, including its web UI:

```sh
cargo install --path . --locked --profile fast --force
bonsai --version
```

Cargo installs into `$CARGO_HOME/bin` (normally `~/.cargo/bin`); ensure that
directory is on `PATH`. Re-run the install command to pick up local changes.
Omit `--profile fast` for the standard release build, or use `--debug` for a
debug installation. `--force` replaces an earlier Cargo-installed copy.

For an installed copy, see [Build Desktop from source](#build-desktop-from-source).

### Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --manifest-path desktop/Cargo.toml
python3 scripts/test_desktop_install.py
.agents/skills/verifier-web/checks/run.sh   # UI module checks; Node.js 20+
bash .agents/skills/verifier-web/checks/compiled.sh # same checks on Cargo's optimized modules
```

See the [development guide](docs/development.md) for
architecture, contribution, build, test, and release details.

## License

[MIT](LICENSE)
