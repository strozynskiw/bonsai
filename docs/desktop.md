# Bonsai Desktop and web UI

Bonsai Desktop includes everything needed to run the local agent. Each open
project gets its own loopback server. The optional CLI can open Desktop
or serve the same interface in a browser with `bonsai web`.

## Install

On **macOS 13 or later**, install Desktop with Homebrew or download the
disk image below. The cask includes the agent, so you can skip the
[CLI formula](getting-started.md#homebrew).

```sh
brew install --cask strozynskiw/bonsai/bonsai-desktop
```

**Both macOS options install the same app.** Check the release notes for
Apple signing and notarization details. If Gatekeeper blocks the app,
[build locally](#build-from-source) or use
[the CLI](getting-started.md#install-the-cli).

On **Debian or Ubuntu**, [add the Bonsai APT repository](apt.md#add-the-repository)
and install `bonsai-desktop`.
You can also install Desktop entirely through your graphical software
installer. The downloaded DEB leaves APT sources unchanged.

For a direct download, choose your operating system and processor on the
[Bonsai Desktop download page](https://bonsaicode.ai/#desktop). You can
also find the `bonsai-desktop-` installers in [GitHub Releases](https://github.com/strozynskiw/bonsai/releases)
starting with v0.9.1. Compare the file's SHA-256 with the release's `SHA256SUMS`
using `shasum -a 256` on macOS or `sha256sum` on Linux.

- **macOS 13+** — Choose `aarch64-apple-darwin.dmg` for Apple Silicon or
  `x86_64-apple-darwin.dmg` for Intel. Open the image, drag **Bonsai** into
  Applications and eject the image.
- **Debian and Ubuntu** — Choose `x86_64-unknown-linux-gnu.deb` for amd64
  or `aarch64-unknown-linux-gnu.deb` for arm64. Open it with the software
  installer, or run `sudo apt install ./filename.deb` from Downloads with
  the actual filename. APT resolves the libraries for your system. If it
  cannot satisfy them, [build on your distribution](#linux-prerequisites).

[Build from source](#build-from-source) if the package is missing. The
desktop installer leaves any existing `bonsai` command alone.

## Run

Open **Bonsai** from Applications on macOS or the app menu on Linux and
choose a folder. [Review workspace trust](#workspace-trust) and
[connect a provider](#provider-setup) when prompted. Desktop starts a
local agent for each project. Closing
the main window quits the app and stops its servers. Finish active work
before closing it.

With the [optional CLI](getting-started.md#install-the-cli) on your `PATH`,
you can also launch from a terminal.

```sh
cd your-project
bonsai ui        # desktop app on this folder
bonsai web       # browser on this folder; --no-open prints a one-time sign-in link
bonsai           # terminal UI, as always
```

- `bonsai ui` returns immediately. Run it in another repository or use
  **Folder → Open Folder…** (⌘O / Ctrl+O) to add that folder to the same window.
  Opening the same folder again switches to its existing view.
- The desktop app restores open projects on launch and skips missing folders.
  If no folder is selected, it tries the latest project in local history,
  then asks you to choose a folder.
- `bonsai web` signs the browser in with a one-time link: the code in the
  address is single-use, expires after two minutes and is removed from the
  address bar on load. Plain `bonsai serve` still prints the address and the
  token file for API clients.
- `bonsai web` takes every `bonsai serve` option (`--bind`, TLS, allowed
  hosts and origins). The desktop app starts one loopback server per open
  project and manages those options itself.

### Switch projects

The sidebar shows the current project's chats. **Today** and **Earlier**
show recent sessions and keep the selected chat, drafts and active work
visible. Choose **Show older** to see more. **New chat** opens the composer
in the current project. Choose a model, set approvals and send the first
message to start the agent.

In a trusted project, type `@car` and choose a file to include in the first
message. Type `/` to see commands available before sending. With an image
model, attach a screenshot using the paperclip, paste it or drop it on the
composer. Use the × beside a preview to remove it. On a phone, all four
images fit without scrolling. Attachments stay in
memory until you choose **Send** or **Queue**.

Click the project name at the top to find another folder by name or path.
From the filter, **↓** focuses the first available project and **↑** the last.
Press **Enter** to open a project or **Esc** to clear the filter.
When folders share a name, the second line shows the shortest parent path
that distinguishes them. Hover over the row to see the full path.

Select the star to pin a project at the top of the switcher across restarts.
Drag pinned projects, or press **Alt+↑** and **Alt+↓**, to put them in your
own order. Pins are stored by folder path. Choose **+** beside any
folder to start a new chat there, or **Add folder** to open a new project.
Switching preserves drafts while the project stays open.

### Find chats and decisions

| Where | What can I do here? |
| --- | --- |
| Chats | Find a conversation, resume it or start a new one. |
| Inbox | See which requests need an answer. |
| Mission Control | Check what is running, waiting or ready for review across open projects. |

The browser opens **Mission Control** at `/`, a new chat at `/new` and a
conversation at `/s/<id>`. Its review and plan add `/review` and `/plan`
to that address. Settings use `/settings` and saved plans use `/plans`
or `/plans/<id>`.

Choose **Inbox** in the top bar on any page. The Inbox badge shows the
number of outstanding requests across open projects. Press **Esc** to
return to the same page, draft and scroll position. Inbox opens over the
page and keeps its address.

**Inbox** groups requests, issues, completed work and running agents. Filter by project or
by outcome. Answer a question or approve a command on its card. Choose
**Deny and explain…** to say what the agent should do instead. For a
request in another project, **Respond** switches to that project's inbox
and focuses the agent. Only the owning project reads the prompt and sends
the decision. Saved projects contribute recorded outcomes only.
**Summary** shows recorded errors and caveats first, followed by the reply,
files, checks and next task. For a failed run with an execution error, expand
**Summary** to find **Reconnect** and **Switch model**. When checks fail,
**Ask to fix** drafts a request without sending it. **Review** opens changes.
**Retry** and **Resume** recheck the run before continuing. A new run gets
its own review status. **Mark reviewed** moves a result to **Reviewed** and
**Restore** returns it to the active list.
Use **J** and **K** to move between rows, **Enter** to open the focused chat
and **A** to focus the first action.
The desktop remembers up to 1,000 reviewed results across launches.
The browser saves this preference locally for the same origin.

**Working** shows elapsed time and active tasks. After two minutes without
events, Bonsai shows the quiet interval. Long tools can still be working.

While a chat is running, edit, move or remove replies above the composer.
They wait for the next turn. **Send now** adds a reply to the running turn
instead: the agent reads it at its next step, after the tools that already
run. If the turn ends first, the reply opens the next one, or waits if the
turn failed. **Stop & send** asks before interrupting work. If a response was
lost, **Check delivery** uses the original request ID. Active goals receive
every reply at the agent's next step.
When a plan's usage limit is reached, the turn waits up to 12 hours for the
reset and then continues once. **Stop** ends the wait and keeps the work.
After an interruption, check the recap in chat and select **Resume** to
continue with existing changes.

If the first answer leaves a chat unnamed, Bonsai gives it a short title
from your request without an extra model call. Hover over the title in
the sidebar, the chat header or Mission Control to see the full name.

Use the magnifying glass to search across projects by name, chat title,
model or session number. Type `#2` to find session 2 in each project.
In the open project it also finds text inside messages: the matching line
appears under the chat, and selecting it opens the chat there.
**Needs you** and **Running** narrow the results to live work. **All**
includes saved history. Press ↑ or ↓ to move between matching chats
across projects, then Enter to open one. Use Tab to reach project actions.
Press **Esc** to clear a query or return to chats. The command palette
(**⌘K** or **Ctrl+K**) also switches projects. It lists your last three
commands, then actions for the current chat, navigation, chats and settings.
Commands that stop or remove work, or change approvals, stay out of the
recent list.

A **chat** is your conversation with Bonsai. An **agent** in **Settings →
Agents** is a helper that a chat can hand work to.

Open **⋯** at the bottom of the sidebar for **Saved plans** and
**Delete chats**. You can also use **⋯** beside a folder in the switcher.
Nothing starts selected. Find chats by title, model or `#number`. Tick
individual chats or choose **All project history**. Filtering keeps your
selection. Check the count, choose **Review** and confirm the folder and
chats. Deletion permanently removes the selected transcripts and drafts.
Project files, settings and saved plans stay.

### Steps in a finished turn

After a turn finishes, routine activity moves under its **steps** disclosure
in chat. Open it to see the actions in order. Adjacent thoughts share one
entry. Failures, pending requests and decisions stay visible. The disclosure
shows the recorded time for the commands it contains when available.

### Terminal output

Chat names actions such as **Search** and **Edit**. Open details for the
exact tool name and retained command output. If Bonsai saved a longer
capture, the terminal card shows its project-relative file path.
Question cards stay visible between folded tool calls. Their result shows
the recorded choice, cancellation or timeout. When a question was asked
separately, chat identifies it as such. A live answer receipt confirms
the browser submitted the answer. Deferred replies do not yet have a
saved delivery receipt.

File searches stay in the normal flow of chat. Expand a search result to
see where the content came from and whether it is untrusted.

Open a **Terminal** card in chat or in **Run details → Activity** to see
the command and its latest output. Expand the earlier lines to read the
retained log. The card stays open as new output arrives. If Bonsai saved
a longer log to disk, the card shows the saved path and the recorded
ending when available. Choose **Open full output** to read the whole log
as plain text, with secrets masked.

### Approvals and context

A request from the open chat appears in one card above the message box.
Several requests show as a list under it, and answered ones stay listed, so
the buttons don't move. For 0.4 seconds after the card changes, mouse clicks
and taps on its buttons are ignored, so a late one can't answer the next
request. Keyboard and screen reader presses always count. File requests show
the change as a colored diff, and the call that is held up reads
**Waiting for you** in the chat.

A message that is only an unknown `/command` is held back with a suggestion.
Press **Send** again to send it as text. This also covers the **New chat** box,
where commands do not run yet.

The **Context** meter at the top of the chat shows how full the model's
context window is. Select it to see what takes the space, by category. When
the chat is idle, open a category and tick messages or tool output to keep,
shorten or leave out together, undo that, or compact the chat. The **Context
size** row holds the model to a smaller window ([Context](context.md#context-size)). `/context` and `/compact` do the same from
the message box. The model picker shows each model's context size and
marks models that are too small for the current chat.

### Export chats and plans

In the command palette, choose **Export transcript as Markdown** or
**Export transcript as JSON**. **Export** on a plan or in **Saved plans**
writes that plan as Markdown. The desktop app saves to your Downloads
folder and shows the full path at the top of the window. If the name is
taken, it adds a number and keeps the existing file. If the file can't be
saved, the same place says so. In a browser, exports are ordinary downloads.

### Mission Control

Choose **Mission Control** in the sidebar, tap the leaf in the top bar
or press **G then M**. The running count covers open projects and excludes
agents waiting for an answer or a slot. With multiple projects open, choose
**All projects** or **This project** and group by status or project. Select
**Open chat** to continue in the project that owns the request or queue.

- **List** opens first. Select an agent to see its current request,
  recent activity, progress and available actions. Use **[** and **]** to
  move between waiting requests, or **J** and **K** to step through agents.
  A single finished chat opens directly in its detail pane.
- **Board** shows pending decisions alongside running, queued, paused
  and finished work. Choose **Review changes** for an idle worktree.
  **Pause goal** and **Resume goal** control ongoing goals. **Stop run**
  asks before interrupting an ordinary run and leaves existing changes intact.

Turn on **Timeline** in **List** to compare each agent’s latest task over
30 minutes, two hours or one day. Stripes show time since the app first
saw a pending request. Dashes mark a queued start. Missing timestamps and
tasks that ended before the window are labeled separately. The app remembers
the toggle, project scope and grouping.

Use the filter to find agents by title, task, model or session number
(for example, `#42`). Board keeps local approval requests visible even
when the filter narrows the other lanes.

The app reads task titles and session metadata from its private agent using
`bonsai-agent ui --history-json`. This read-only command lists local paths and
session metadata, including the latest recorded completion status. It is unavailable over HTTP.
Bonsai skips missing folders and starts servers for historical projects
only when you open them. Each project keeps its own workspace trust and
server credentials.

With multiple projects open, choose **⋯ → Close this project…**
to stop one server and remove the folder from automatic reopening. Its
saved chats remain available. Closing the window stops all servers.
Bonsai remembers the last chat in each open project and falls back to the
most recently updated chat. An empty project opens a blank chat.
Interrupted runs don't automatically resume.

### Settings

The gear opens **Settings**. You can also press **⌘,** on macOS (**Ctrl+,**
elsewhere). Escape returns to your work. Appearance includes a chat preview,
theme, text size, density and reduced motion.

In **New chats**, compare **All projects** with the current folder.
Choose a model, Code or Plan, approval level, workspace and whether to
keep working. **Use default** removes an individual override. The desktop
app saves these choices in its app configuration directory. Project
overrides follow the folder path, even if another project has the same
name. They apply to new chats. Existing sessions and selections you
already made in a draft keep their settings.

In an idle chat, open the command palette with **⌘K** or **Ctrl+K**.
On a phone, choose **⋯ → Command palette**. Use **Switch to the plan
agent** or **Switch to the coding agent** to keep the current conversation
while changing agents. The plan agent is read-only. You can also send a
planning request from the plan canvas.

**Agents**, **Skills** and **MCP servers** list what the current project can
use, with a switch for each entry.

- **Agents**: read and edit the instructions, choose which tools an agent
  may use, and give it its own model, reasoning effort and backup model.
  **Same as chat** follows the chat. Built-in agents keep their instructions.
- **Skills**: read the full text of a skill. **Add skill** takes a `SKILL.md`
  file or pasted text and shows what it will add before saving.
- **MCP servers**: see the command or address, the tools it offers and any
  connection problem. **Add server** takes a web address or a program on this
  computer. A program runs with your user account, so Bonsai shows the exact
  command and asks before it saves or starts anything. Enter the names of
  environment variables, never the keys themselves.

New entries go to this project or to all projects. A restricted project
can't change its own entries. Changes apply to new chats.

The model picker searches connected providers. An unavailable model
blocks sending until you choose an available one. Approval levels are
limited by the server, with Ask as the fallback. Yolo can only be chosen
for an individual agent. Alerts still require separate permission per
project.

### Workspace trust

For a new project, Desktop shows the full folder path before loading
project settings. Check the path, then choose one of the following.

- **Keep restricted** is the default. You can chat, edit files and review
  changes. Bonsai skips the project's instructions, settings, skills,
  hooks, agents and MCP servers.
- **Trust folder** enables those resources for this folder. Only trust
  projects you know. Hooks and MCP servers can run code on your computer.
  Tool approvals remain separate.
- **Cancel** closes the prompt and skips opening this folder. Bonsai asks
  again next time.

Desktop and the CLI remember the same [decision](security.md#workspace-trust)
for each project. To change it, open **Settings → Project → Manage
workspace trust…**. Finish running tasks and pending approvals, and save
any unsent drafts. Choose **Trust and reopen** or **Restrict and reopen**.
Desktop restarts that project's agent and leaves other open projects alone.
Cancelling a review keeps the current choice. The browser only displays trust.

### Provider setup

The desktop app checks your global Bonsai provider and model when opening
each folder. If the key is available, the workspace opens directly. If it
is missing, choose a connected provider for this project or connect a new
one and make it your global default. Closing the setup window cancels opening
the folder. Connecting a provider leaves your trust decision unchanged.

The desktop app uses the same [credential storage](providers.md#credential-storage)
preference as the terminal. Keys saved in a protected file or the OS keyring
work across folders. Session-only keys expire when the project closes. A
Dock launch may lack environment variables from your shell. The app does
not load a new folder's `.env` into its server process.

Initial desktop setup runs in a local dialog before the server starts.
In a chat, click the model name and choose **+ Connect provider**. If no
providers are connected, **Connect provider** appears directly in the composer.
Search for a service, select it, and follow its instructions. After saving,
select **Choose model** to use it in the current chat, or **Done** to keep
the current model. A saved API key is checked on first use.

You can also use `/authorize`. Under **Settings → Providers**,
choose **Manage** to update a connection. The browser has the same dialog, and
`bonsai web` can start without credentials. Codex imports an existing
CLI login on the machine running Bonsai. Both graphical forms render the same
core schema, including service endpoints, optional context-window overrides and
credential storage choices from the TUI.

Under **Settings → Providers**, **Test connection** makes a read-only
discovery request. Some model listings are public or unavailable, so a
successful probe cannot prove that a particular chat model accepts the key.
On a failed turn, choose **Reconnect** and **Apply to chat** to reload the
connection, or **Switch model** to use a different one. Retry separately.

In the picker, use **Favorite** to save up to 100 models and **Recent**
to revisit the last eight choices. **Compare** holds the first model while you move through
the list or search. The picker shows catalog capabilities and limits when
known. Choose **End comparison** to clear the comparison.

### Notifications and shortcuts

Open **Settings → Notifications**, turn on **Desktop alerts**, and choose
approvals, questions, finished runs or stopped runs. Keep the workspace
open. Clicking an approval or question alert focuses that request in
chat. If the request has already closed, Bonsai tells you. Selecting
the session name on an inbox card takes you to the same place. Opening
a request leaves it unanswered.

The desktop app remembers your choices per folder. Both desktop and browser
banners show only the session number and event. Session titles, commands,
questions and project names stay off the lock screen. Browser alerts appear
only when the tab is hidden. Bonsai dismisses pending browser alerts when
it learns that someone answered the request. Sleeping tabs can delay updates.

Bonsai checks background sessions for the latest finished run, including
short runs that start and finish between checks. If several runs finish
in the same session between checks, only the latest can trigger an alert.
Opening saved chats leaves past results silent.

To check delivery, choose **Send test alert** under **Settings →
Notifications**. The test works in the foreground with desktop alerts
enabled. It uses a fixed message and leaves your event choices alone.
If the test succeeds but you see no banner, check Focus or Do Not Disturb
and your system’s notification settings. For session alerts, also check
that you selected at least one event. The test button requires a desktop
app with test support or a browser that allows notifications.

| Action | macOS | Linux |
| --- | --- | --- |
| Show the last active Bonsai window from another app | ⌘⌥B | Ctrl+Alt+B |
| Open a waiting session in the desktop app | ⌘⇧J | Ctrl+Shift+J |
| Open the command palette in either UI | ⌘K | Ctrl+K |
| Browse palette results | Page Up / Page Down | Page Up / Page Down |
| Delete the focused chat in the sidebar | ⌫ | Delete or Backspace |
| Toggle Focus mode in a wide chat | `⌘\` | `Ctrl+\` |
| Send a message | Enter or ⌘Enter | Enter or Ctrl+Enter |
| Start a new line | Shift+Enter | Shift+Enter |
| Stop the current run (asks before interrupting file changes) | ⌘. | Ctrl+. |
| Open inbox | ⌘I | Ctrl+I |
| Move through inbox cards and focus actions | J / K then A | J / K then A |
| Open focused card | Enter | Enter |
| Choose model | ⌘Shift+M | Ctrl+Shift+M |
| Review changes outside text fields | G then R | G then R |
| Previous or next request outside text fields | `[` or `]` | `[` or `]` |
| Find sessions or agents outside text fields | `g` then `s` | `g` then `s` |
| Previous or next chat outside text fields | `k` or `j` | `k` or `j` |
| Return to Mission control outside text fields | `g` then `m` | `g` then `m` |

In the palette, type a session number such as `#7` to jump to a session.
Include a project name to narrow the results. Search for a settings page
or an action such as **Mission Control**. Choose **Open inbox** or type
`/inbox` at the start of a message to browse requests and results.

The desktop tray counts sessions with pending requests across open projects.
The **Inbox** badge counts individual requests across open projects.
**Folder → Open Waiting Session** works even with alerts off or the tray
hidden. When a request is waiting, the bracket keys also open the inbox
from Review, Plan and Settings. Use Tab to focus a decision, then Enter
to select it. Find more keys in **Settings → Shortcuts**.

- **macOS** — Launch the installed `Bonsai.app` for native alerts. An
  unbundled development binary cannot request permission. If alerts are
  blocked, check **System Settings → Notifications → Bonsai**.
- **Linux** — Alerts need a desktop notification service on D-Bus. Clicking
  an alert requires notification actions, and the tray needs an indicator
  host. The global shortcut may be unavailable on Wayland or if another app
  has claimed it. The in-app shortcut still works.

### How `bonsai ui` finds the app

In order: `BONSAI_DESKTOP` (path to the app's executable), `bonsai-desktop`
next to the `bonsai` binary, `/Applications/Bonsai.app` and
`~/Applications/Bonsai.app` on macOS, `~/.local/bin/bonsai-desktop` on Linux,
then `bonsai-desktop` on `PATH`. If none exists it explains how to install the
app and points at `bonsai web`.

### How Desktop starts its agent

Desktop checks the bundled `bonsai-agent` version before starting a project
or reading history. On macOS it lives inside `Bonsai.app/Contents/MacOS`.
The Debian package installs it in `/usr/lib/bonsai-desktop`. Desktop never
selects a CLI from your shell or `BONSAI_BIN`. Reinstall the app if the
agent is missing or incompatible. No service is installed at login.

## Update

Finish active work and quit Desktop. If you installed the Homebrew cask,
run `brew upgrade --cask bonsai-desktop`. With the [APT repository](apt.md#update),
use your system's software updater or run `sudo apt update` followed by
`sudo apt install --only-upgrade bonsai-desktop`. For direct downloads,
install the newer disk image or DEB over the previous version.
The UI and agent update together.
For a source installation, repeat `scripts/desktop.sh install` in the
updated checkout. If you have an older user installation on Linux, remove
its launcher and old app before switching to the system package so the
menu opens the correct version. Keep any CLI you still use.

If your build offers automatic updates, they apply to the entire Mac app
or AppImage. The Debian package always uses the system package manager.
The [CLI update](getting-started.md#staying-up-to-date) is independent.
Desktop and the CLI share local settings, credentials and project history.
Check [database compatibility](compatibility.md#automatic-upgrade-backup-and-rollback)
before switching to an older version.

## Uninstall

Quit Desktop. For Homebrew, run `brew uninstall --cask bonsai-desktop`.
For a direct macOS download, move **Bonsai.app** to the Trash. For the Debian
package use your software manager or run `sudo apt remove bonsai-desktop`.
The private agent goes with the app. A manually downloaded DEB does not
enroll your machine in a package repository.

For the default Linux source or CI installation, the app owns
`~/.local/bin/bonsai-desktop`, `~/.local/lib/bonsai-desktop/bonsai-agent`,
`~/.local/share/applications/dev.bonsai.desktop.desktop` and
`~/.local/share/icons/hicolor/128x128/apps/dev.bonsai.desktop.png`.
Remove those files if you no longer want the user copy. Leave
`~/.bonsai` intact to keep settings and history for the CLI or a reinstall.

## Develop

One command builds both crates and runs the app on the current folder, with
the app's and the server's logs in your terminal:

```sh
cargo run --locked -- ui        # desktop app; Ctrl+C quits it and stops its servers
cargo run --release ui          # same workflow with optimized release builds
cargo run --locked -- web       # same UI in the browser
```

When run from this checkout's build output, `bonsai ui` builds `desktop/`
with the matching debug, release or fast profile and runs it in the foreground
against that CLI (set `BONSAI_DESKTOP` to use another app instead). Installed
copies use the installed app. The web UI's files live in
`src/server/ui/assets/`. Cargo minifies and precompresses them at compile time
in every profile, so `cargo run` picks up changes without Node.js or npm.
Source launches of the app also skip the
single-instance handoff. Otherwise a running installed Bonsai app would take
over the launch and show the folder through its own agent.

Only development launches can point the app at a checkout's engine with
`BONSAI_BIN`. Packaged builds enable the `bundled-agent` feature.

`scripts/desktop.sh` wraps the common cases:

```sh
scripts/desktop.sh dev [FOLDER]        # the same as cargo run -- ui, in FOLDER
scripts/desktop.sh dev --fast [FOLDER] # near-release speed: profile `fast`, ~10 s rebuilds
scripts/desktop.sh web --fast [FOLDER] # the same UI in your browser
scripts/desktop.sh install             # install Desktop from this checkout
scripts/desktop.sh package             # create a DMG or DEB without installing
scripts/desktop.sh install --from-ci   # install a successful master build
```

Debug builds are quick to rebuild but slow to run. Release builds run fast but
take minutes to link (thin LTO, one codegen unit). The `fast` profile sits in
between: release optimizations without LTO, incremental. The first build
compiles every dependency once (about 4 minutes); after a UI or server change
it rebuilds in about 10 seconds. `--fast` runs the app directly with
`BONSAI_DESKTOP_DEV=1`, so a running installed app can't take the launch over.

## Build from source

Install [Rust](https://rustup.rs/), Git and Python 3. On macOS install
the Xcode Command Line Tools. The build installs the Tauri CLI version
pinned in `desktop/tauri-cli.version` when needed. For Linux see below.

- `scripts/desktop.sh install` builds the optimized pair. On macOS this
  installs to `~/Applications` or replaces an existing copy in
  `/Applications`. Set `BONSAI_APP_DIR` to choose a destination. On Linux
  it installs to `~/.local/bin/bonsai-desktop` and
  `~/.local/lib/bonsai-desktop/bonsai-agent` and registers a menu entry.
  `BONSAI_INSTALL_DIR` overrides the bin directory. The private library
  directory sits next to that directory.
- `scripts/desktop.sh package` puts native installers under
  `desktop/target/packages/`. Use this wrapper to stage the private agent
  and build the complete app.
- `scripts/desktop.sh install --from-ci [RUN_ID]` uses an authenticated
  `gh` client to fetch a successful push to master and check its commit.
  [Rust workflow](https://github.com/strozynskiw/bonsai/actions/workflows/rust.yml)
  builds cover Apple Silicon and x86-64 Ubuntu. On Linux this extracts a
  user copy with `dpkg-deb` and needs the runtime libraries already installed.
  CI artifacts expire and do not carry a signed release manifest.

### Linux prerequisites

Use a graphical Linux session with WebKitGTK 4.1. On Debian 12+ or Ubuntu
22.04+, install the native build and packaging tools first:

```sh
sudo apt update
sudo apt install build-essential pkg-config curl wget file libxdo-dev \
  libssl-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev patchelf dpkg-dev desktop-file-utils
scripts/desktop.sh install
```

For other distributions, use the equivalent packages from the
[Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux).
The CLI and browser server also work without a graphical session.
Desktop needs X11 or Wayland. The Debian package and `scripts/desktop.sh install`
use a native executable and need no FUSE support. If you build an AppImage
yourself, see the [FUSE troubleshooting guide](https://docs.appimage.org/user-guide/troubleshooting/fuse.html).

The Linux renderer follows Wry's current WebKitGTK defaults: WebKit's
optional process sandbox is not enabled. This is tracked in
[wry#935](https://github.com/tauri-apps/wry/issues/935). The server enforces
the same workspace trust and agent permissions as the TUI and browser UI.

### Test the Linux desktop

The desktop unit tests use `dbus-daemon` to check that an immediate
notification click opens the right request and a dismissal leaves it alone.
They run on a private bus without displaying a banner on your desktop.

The Linux package job tests the installed app on two private displays.
Both open a new folder and choose **Keep restricted**. The X11 check first
cancels the prompt and verifies that it appears on the next launch. It
connects a mock provider through the app, grants trust in Settings and
restricts the project again. The test restores the window with Ctrl+Alt+B
and starts a chat from the command palette. It asks a read-only question
about one line, requests a fix on another, and follows both links back to
the diff. The original chat draft must survive both trips through Review.

On Wayland it runs Sway with XWayland disabled, checks
the approval banner delivered to Mako, and clicks it with a virtual mouse.
Both the notification and Ctrl+Shift+J must focus the pending request
without answering it. Each test uses a temporary home, a private D-Bus
session and a local mock model. No API key or running desktop is needed.

To run the same checks from the repository root on Debian or Ubuntu, install
the Linux build prerequisites above and run these commands as a regular user.

```sh
sudo apt-get install -y procps dbus-daemon at-spi2-core libatk-adaptor python3-pyatspi \
  xvfb xauth x11-utils openbox xdotool sway mako-notifier python3-dbus
cargo test --locked --manifest-path desktop/Cargo.toml
scripts/desktop.sh package
# Install the resulting .deb as described above, then run
/usr/bin/python3 scripts/test_linux_desktop.py /usr/bin/bonsai-desktop
/usr/bin/python3 scripts/test_linux_desktop.py --wayland /usr/bin/bonsai-desktop
```

## Release setup

Tagged builds package macOS and Linux on both architectures. The release
job signs `desktop-manifest.json` with the release key. Native installers
can ship without an updater key. Configure Developer ID signing and
notarization for public macOS downloads with `APPLE_CERTIFICATE`,
`APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`,
`APPLE_PASSWORD` (app-specific) and `APPLE_TEAM_ID`. Local Mac builds
use ad-hoc signing when no identity is configured.

To also publish automatic updates for the Mac app and Linux AppImage,
generate a key pair and keep its private half secret.

```sh
cargo tauri signer generate -w ~/.tauri/bonsai-desktop.key
```

Set the repository variable `BONSAI_DESKTOP_UPDATER_PUBKEY` to the
printed public key and the secrets `TAURI_SIGNING_PRIVATE_KEY` and
`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` to the key file contents and
password. The release then includes signed update bundles and `latest.json`.
Losing the private key requires users to reinstall manually. Verify the
Homebrew cask after the tap change merges before advertising it.

### Verify a public release

1. Check that the release tag matches both Cargo manifests. The signed
   desktop manifest must list both Mac disk images and both Debian packages.
   The website shows direct download links when a published `vX.Y.Z` tag
   includes all four installers and both manifest files. GitHub should show
   it as the latest release, unless the tag is a candidate such as
   `v1.2.3-rc.1`.
2. On clean machines, install from the downloaded packages and open a project
   with no `bonsai` command available. Test [workspace trust](#workspace-trust)
   and provider setup, make an edit, review the diff and quit. Check that no project agent remains. Repeat on
   a machine with an existing CLI and confirm the CLI is unchanged.
3. Exercise an upgrade with existing history and remove the app. Verify that
   the profile and CLI still work. Check [recovery](compatibility.md#manual-backup-and-recovery)
   before making a release that changes the database schema.
