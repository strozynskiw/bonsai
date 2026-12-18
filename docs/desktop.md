# Desktop app and web UI (preview)

bonsai has three front ends over one engine:

| Command | What opens | Needs |
| --- | --- | --- |
| `bonsai` | The terminal UI | The CLI |
| `bonsai web` | The built-in web UI in your browser | The CLI |
| `bonsai ui` | The desktop app, on the current folder | The CLI **and** the desktop app |

The engine is always the `bonsai` CLI. The web UI is embedded in the CLI and
served by `bonsai serve`. The desktop app adds a native window around that same
web UI and never carries a second engine, so the TUI, the browser and the app
work on the same sessions, settings and history.

## Install

To install both products together, [download a preview](#install-a-preview-without-compiling)
or [build from source](../README.md#install-the-optimized-desktop-app-and-agent).

### Tagged desktop releases

The desktop release job needs a signing key. Some versions, including
v0.8.0, publish only the CLI. Use the following options when the release
includes desktop bundles. Install the CLI first ([README](../README.md#install)).

**macOS (Homebrew):**

```sh
brew install --cask strozynskiw/bonsai/bonsai-desktop
```

**macOS (direct):** download `bonsai-desktop-<tag>-aarch64-apple-darwin.dmg`
(Apple Silicon) or `…-x86_64-apple-darwin.dmg` (Intel) from the
[latest release](https://github.com/strozynskiw/bonsai/releases) and drag
**Bonsai** to Applications.

**Linux:** download `bonsai-desktop-<tag>-<arch>.deb` and install it with
`sudo apt install ./bonsai-desktop-….deb`, or use the AppImage:

```sh
chmod +x bonsai-desktop-*.AppImage
mkdir -p ~/.local/bin
mv bonsai-desktop-*.AppImage ~/.local/bin/bonsai-desktop
```

Every release asset is listed with its SHA-256 in the signed
`desktop-manifest.json` (same Ed25519 release key as the CLI manifest) and
carries GitHub build provenance.

## Run

```sh
cd your-project
bonsai ui        # desktop app on this folder
bonsai web       # browser on this folder; --no-open only prints the address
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

Click the project name at the top to find another folder. Select its star
to pin it at the top of the switcher across restarts. Pins are stored by
folder path. When two folders have the same name, the labels include the
shortest parent path that distinguishes them. Choose **+** beside any
folder to start a new chat there, or **Add folder** to open a new project.
Switching preserves drafts while the project stays open.

**Activity** shows chats from open projects, grouped by **Needs you**,
**Running**, **Queued** and **Recent**. Select a row to open the chat in
its own project. Waiting requests take precedence over running work.
The activity list shows elapsed time, progress and blockers. Closed
projects stay out of this live view.

**Inbox** groups requests, issues, completed work and running agents. Filter by project or
by outcome. Answer a question or approve a command on its card. For a
request in another project, **Respond** switches to that project's inbox
and focuses the agent. Only the owning project reads the prompt and sends
the decision. Saved projects contribute recorded outcomes only.
**Summary** shows the last reply, files, checks, caveats and next task when
recorded. **Review** opens changes. **Ask to fix** drafts a request for failed
checks without sending it. **Retry** and **Resume** recheck the run before
continuing. A new run gets its own review status. **Mark reviewed** moves a
result to **Reviewed** and **Restore** returns it to the active list.
The desktop remembers up to 1,000 reviewed results across launches.
The browser saves this preference locally for the same origin.

**Working** shows elapsed time and active tasks. After two minutes without
events, Bonsai shows the quiet interval. Long tools can still be working.

While a chat is running, edit, move or remove replies above the composer.
**Stop & send** asks before interrupting work. **Send now** sends an idle
reply. If a response was lost, **Check delivery** uses the original request
ID. Active goals still receive steering at a model boundary.
After an interruption, check the recap in chat and select **Resume** to
continue with existing changes.

Use the magnifying glass to search across projects by name, chat title,
model or session number. **Needs you** and **Running** narrow the results
to live work. **All** includes saved history. Use the arrow keys to
browse results and Enter to open one. Press **Esc** to clear a query or
return to chats. The command palette (**⌘K** or **Ctrl+K**) also switches
projects.

Open **⋯** at the bottom of the sidebar for **Saved plans** and
**Manage history**. You can also use **⋯** beside a folder in the switcher
to manage its history. Choose a session or **All project history** and
check the folder and session count before confirming. Deletion permanently
removes the selected history and keeps project files, settings and saved plans.

### Mission Control

Choose **Mission Control** in the sidebar or press **G then M** to see the
current project. The sidebar moves into the **Show sessions** drawer.
**New chat** still opens the composer directly.

- **Decision desk** opens first. Select an agent to see its current request,
  recent activity, progress and available actions. Use **[** and **]** to
  move between waiting requests, or **J** and **K** to step through agents.
  **Open chat** takes you to the full conversation.
- **Work board** shows pending decisions alongside running, queued, paused
  and finished work. Choose **Review changes** for an idle worktree.
  **Pause goal** and **Resume goal** control ongoing goals. **Stop run**
  asks before interrupting an ordinary run and leaves existing changes intact.
- **Run timeline** shows the latest task per agent over 30 minutes, two
  hours or one day. Select a row to inspect it. Stripes show time since
  the app first saw a pending request. Dashes mark a queued start. Missing
  timestamps and tasks that ended before the window are labeled separately.

Use the filter to find agents by title, task, model or session number
(for example, `#42`). The Work board keeps approval requests visible even
when the filter narrows the other lanes.

The app reads task titles and session metadata from the local CLI using
`bonsai ui --history-json`. This read-only command lists local paths and
session metadata, including the latest recorded completion status. It is unavailable over HTTP.
Bonsai skips missing folders and starts servers for historical projects
only when you open them. Each project keeps its own workspace trust and
server credentials. Use the same source revision for the app and CLI.

With multiple projects open, choose **⋯ → Close this project…**
to stop one server and remove the folder from automatic reopening. Its
saved chats remain available. Closing the window stops all servers.
Bonsai remembers the last chat in each open project and falls back to the
most recently updated chat. An empty project opens a blank chat.
Interrupted runs don't automatically resume.

### Settings

The gear opens **Quick settings** beside the chat. Pick **All settings**
or press **⌘,** on macOS (**Ctrl+,** elsewhere) for the full library.
Escape returns to your work. Appearance includes a chat preview, theme,
text size, density and reduced motion.

In **Agent defaults**, compare **All projects** with the current folder.
Choose a model, Code or Plan, approval level, workspace and whether to
keep working. **Use default** removes an individual override. The desktop
app saves these choices in its app configuration directory. Project
overrides follow the folder path, even if another project has the same
name. They apply to new chats. Existing sessions and selections you
already made in a draft keep their settings.

The model picker searches connected providers. An unavailable model
blocks sending until you choose an available one. Approval levels are
limited by the server, with Ask as the fallback. Yolo can only be chosen
for an individual agent. Alerts still require separate permission per
project.

### Provider setup

The desktop app checks your global Bonsai provider and model when opening
each folder. If the key is available, the workspace opens directly. If it
is missing, choose a connected provider for this project or connect a new
one and make it your global default. Closing the setup window cancels opening
the folder. Provider setup leaves workspace trust unchanged.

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

You can also use Quick settings or `/authorize`. Under **Settings → Providers**,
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
or an action such as **Agent activity**. Choose **Open inbox** or type
`/inbox` at the start of a message to browse requests and results.

The desktop tray counts sessions with pending requests across open projects.
**Needs you** counts individual requests in the current workspace.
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

### How the app finds the CLI

When started by `bonsai ui`, the app uses exactly the CLI that launched it.
Started any other way it asks your login shell (`command -v bonsai`), then
checks the installer, Homebrew and cargo locations (`~/.local/bin`,
`/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`). Set `BONSAI_BIN` to
override. If the CLI is missing, or too old to serve the web UI, the app says
so and how to install or update it.

## Update

For a preview or a local build, [repeat the installation](../README.md#update-the-desktop-app-and-cli)
to update both parts together. Updating only the CLI can change the web UI
served to the desktop app. The preview has no desktop updater key.

Signed releases support independent updates.

| Product | Updates with |
| --- | --- |
| CLI | Automatically at TUI startup, or `bonsai update` (`brew upgrade bonsai` for Homebrew installs) |
| Desktop app | Itself: it checks for a newer signed release on launch and asks before installing (`brew upgrade --cask bonsai-desktop` also works) |

The app only installs updates whose signature matches the public key built
into it, and only for the version that signature names, so an old signed build
cannot be replayed as an "update". Source builds have no key and never update
themselves.

Because the app runs the CLI, keep the CLI current; the app tells you when it
is too old for the UI.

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
over the launch and show the folder through its own, older CLI.

The command is `cargo run -- ui` (a subcommand, not `--ui`). The app shows
whatever UI the CLI behind it serves, so "which version am I seeing" is
always a question about the CLI.

`scripts/desktop.sh` wraps the common cases:

```sh
scripts/desktop.sh dev [FOLDER]        # the same as cargo run -- ui, in FOLDER
scripts/desktop.sh dev --fast [FOLDER] # near-release speed: profile `fast`, ~10 s rebuilds
scripts/desktop.sh web --fast [FOLDER] # the same UI in your browser
scripts/desktop.sh install             # release-build this checkout, install CLI + app
scripts/desktop.sh install --from-ci   # install the newest master preview from GitHub
```

Debug builds are quick to rebuild but slow to run. Release builds run fast but
take minutes to link (thin LTO, one codegen unit). The `fast` profile sits in
between: release optimizations without LTO, incremental. The first build
compiles every dependency once (about 4 minutes); after a UI or server change
it rebuilds in about 10 seconds. `--fast` runs the app directly with
`BONSAI_DESKTOP_DEV=1`, so a running installed app can't take the launch over.

The install commands do the following:
- They put the CLI in `~/.local/bin` (override with `BONSAI_INSTALL_DIR`)
  and keep the old one as `bonsai.previous`.
- They put the app in `/Applications` if it is already there, else in
  `~/Applications`, quitting a running copy first (override with
  `BONSAI_APP_DIR`). On Linux both install commands put the native executable at
  `~/.local/bin/bonsai-desktop` (also follows `BONSAI_INSTALL_DIR`).
  This uses the system WebKitGTK libraries and does not require FUSE.
  A replaced macOS bundle is kept as `Bonsai.previous.app` beside the app.
- `install` installs the required Tauri CLI automatically if it is missing
  or a different version is installed.
  Its version is pinned in `desktop/tauri-cli.version`, shared with CI.
- Linux installations also add the app and icon to the user's application
  menu under `${XDG_DATA_HOME:-~/.local/share}`.

### Install a preview without compiling

The Rust workflow builds the optimized CLI and desktop app together on
Apple Silicon macOS and x86-64 Ubuntu 24.04. For a published archive, follow
the [download and checksum instructions](../README.md#install-the-desktop-preview-without-compiling).
The archive includes its own `install.sh`. Run it from the extracted preview,
not the source repository, where `install.sh` installs the signed CLI alone.
The archive's `COMMIT` identifies the build even when the version number
matches an older release.

To install directly from Actions instead, use an authenticated GitHub CLI
(`gh`) with access to Actions artifacts. From the repository root, run
the following commands.

```sh
scripts/desktop.sh install --from-ci
export PATH="$HOME/.local/bin:$PATH"
bonsai ui
```

The installer selects the latest successful push to `master`. Append a
numeric run ID to select an earlier successful push within the 14-day
retention period. The installer checks the archive's commit against the
run and checks for both executables before replacing either. Previews lack
release signatures and automatic desktop updates. Repeat the command to
update, or use the signed release packages above.

On Ubuntu 24.04, install the runtime libraries first with
`sudo apt install libwebkit2gtk-4.1-0 libayatana-appindicator3-1 libxdo3 librsvg2-2`.
The Linux preview uses system libraries and needs a graphical desktop.
For incompatible distributions, ARM Linux or Intel Macs, use
`scripts/desktop.sh install` with the build prerequisites below.

For automated checks against an isolated home and a mock model, see the
`verifier-web` skill (`.agents/skills/verifier-web/SKILL.md`).

## Build from source

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path desktop/Cargo.toml
```

Put `desktop/target/release/bonsai-desktop` next to `target/release/bonsai`
(or set `BONSAI_DESKTOP`) and `bonsai ui` will use it. Native bundles
(`.app`, `.dmg`, `.deb`, AppImage) come from the Tauri CLI:

```sh
cargo install tauri-cli --version "=$(cat desktop/tauri-cli.version)" --locked
cd desktop
cargo tauri build -- --locked
```

### Linux prerequisites

Use a graphical Linux session with WebKitGTK 4.1. On Debian 12+ or Ubuntu
22.04+, install the native build and packaging tools first:

```sh
sudo apt update
sudo apt install build-essential pkg-config curl wget file libxdo-dev \
  libssl-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev patchelf
cargo run --release ui
# Or install both products for use outside this checkout:
scripts/desktop.sh install
export PATH="$HOME/.local/bin:$PATH"
bonsai ui
```

For other distributions, use the equivalent packages from the
[Tauri Linux prerequisites](https://v2.tauri.app/start/prerequisites/#linux).
The CLI and browser UI also work without a graphical session; the desktop
app needs X11 or Wayland. Choose the release asset matching your CPU
(`x86_64` or `aarch64`).

Downloaded AppImages require working FUSE support. If your system does not provide it,
use the [AppImage extraction fallback](https://docs.appimage.org/user-guide/troubleshooting/fuse.html):

```sh
APPIMAGE_EXTRACT_AND_RUN=1 bonsai ui
```

This extracts a temporary copy at each launch and cleans it up on exit.
Installing the `.deb` release or using `scripts/desktop.sh install` avoids
the AppImage/FUSE requirement.

The Linux renderer follows Wry's current WebKitGTK defaults: WebKit's
optional process sandbox is not enabled. This is tracked in
[wry#935](https://github.com/tauri-apps/wry/issues/935). The server enforces
the same workspace trust and agent permissions as the TUI and browser UI.

### Test the Linux desktop

The desktop unit tests use `dbus-daemon` to check that an immediate
notification click opens the right request and a dismissal leaves it alone.
They run on a private bus without displaying a banner on your desktop.

The Linux preview job tests the installed app on two private displays.
On X11 it restores the window with Ctrl+Alt+B and starts a chat from the
command palette. It asks a read-only question about one line, requests a
fix on another, and follows both links back to the diff. The original chat
draft must survive both trips through Review.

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
cargo build --locked
cargo build --locked --manifest-path desktop/Cargo.toml
/usr/bin/python3 scripts/test_linux_desktop.py target/debug/bonsai desktop/target/debug/bonsai-desktop
/usr/bin/python3 scripts/test_linux_desktop.py --wayland target/debug/bonsai desktop/target/debug/bonsai-desktop
```

## Release setup

Desktop bundles are built by the `desktop` job of `release.yml`, which stays
off until its updater key exists, so CLI releases never depend on it. To turn
it on once:

1. Generate the updater keypair and keep the private half secret:

   ```sh
   cargo tauri signer generate -w ~/.tauri/bonsai-desktop.key
   ```

2. In the repository settings add the variable
   `BONSAI_DESKTOP_UPDATER_PUBKEY` (the printed public key) and the secrets
   `TAURI_SIGNING_PRIVATE_KEY` (the private key file's contents) and
   `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
3. Optional, for Gatekeeper-clean macOS builds: `APPLE_CERTIFICATE`,
   `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_ID`,
   `APPLE_PASSWORD` (app-specific password) and `APPLE_TEAM_ID`. Without them
   the app is ad-hoc signed and macOS asks for confirmation on first open.

Each tagged release then adds, per platform, the installers
(`.dmg`, `.deb`, AppImage), the signed update bundles, `latest.json` (the
updater feed) and the signed `desktop-manifest.json`. The Homebrew tap
workflow verifies that manifest and updates `Casks/bonsai-desktop.rb` next to
the formula. Losing the updater private key means existing installs can no
longer update themselves; they would need a manual reinstall.
