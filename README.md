# bonsai

A fast, extensible terminal coding agent built in Rust. Bonsai can inspect,
edit, run, debug, verify, and review software from an interactive TUI, browser,
desktop app, or headless command.

![bonsai diagnosing a failing test, editing the code, and re-running the tests](.github/assets/task-flow.gif)

> [!WARNING]
> Bonsai is pre-1.0 software. It can modify files, execute commands, and call
> external services. Use version control, review changes, and keep backups.

## Features

- **Terminal-first workflow** — coding, planning, and read-only review agents in
  one responsive TUI.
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
- **Web UI and desktop app (preview)** — supervise parallel agents, approve
  actions, review worktree changes, and work with plans from one interface.
- **Local server API (preview)** — `bonsai serve` exposes the same engine over
  authenticated loopback HTTP + Server-Sent Events for custom UIs, with scoped
  tokens, approvals, artifacts, and live goal state.
- **Editor integration (preview)** — `bonsai acp` speaks the Agent Client
  Protocol, so Zed (and VS Code via the ACP Client extension) can run bonsai
  threads with diffs, permission prompts, history, and model/autonomy pickers.

## Install

These methods install the agent CLI, including the browser UI. For the native
desktop app and its matching CLI, follow the [UI instructions](#ui) below.

### Homebrew

```sh
brew install strozynskiw/bonsai/bonsai
```

### Installer

```sh
curl -fsSL https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh | sh
```

### From source

Requires a recent stable Rust toolchain:

```sh
cargo install --git https://github.com/strozynskiw/bonsai.git --locked bonsai
```

Prebuilt releases support macOS 13+ and Ubuntu 22.04+ on Apple Silicon,
x86-64, and Linux arm64 where applicable.

## UI

Bonsai offers a **desktop app** (`bonsai ui`) and a **browser UI**
(`bonsai web`). Both run the agent locally and share the terminal UI's
provider settings, sessions, and history. The browser UI is included in the
CLI; the native desktop app is a separate executable.

From a Bonsai checkout:

| Goal | Command |
| --- | --- |
| Build and launch the optimized GUI | `cargo run --release ui` |
| Build and install the optimized GUI + agent | `scripts/desktop.sh install` |
| Install a prebuilt GUI + agent from `master` | `scripts/desktop.sh install --from-ci` |

The [prebuilt preview](docs/desktop.md#install-a-preview-without-compiling)
requires an authenticated GitHub CLI (`gh`) and supports Apple Silicon macOS
and x86-64 Linux with Ubuntu 24.04-compatible libraries. It skips compilation.
For other Macs and Linux systems, build locally using the steps below.

### Install the optimized desktop app and agent

This is the source-install workflow for macOS and Linux. It builds and
installs **both products in release mode**, ready to use from any project.

**1. Install build prerequisites.** You need current stable Rust/Cargo (Rust 1.98+),
Git, and a C compiler/linker. There is no separate Node.js or npm build step.
Install Rust with [rustup](https://rustup.rs/) if Cargo is not available yet.

On **macOS**, install the Xcode Command Line Tools if needed:

```sh
xcode-select --install
```

On **Debian/Ubuntu Linux**, install the native GUI libraries and build tools:

```sh
sudo apt update
sudo apt install build-essential git pkg-config curl wget file libxdo-dev \
  libssl-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev patchelf
```

The Linux desktop app needs a graphical X11 or Wayland session. See the
[Linux guide](docs/desktop.md#linux-prerequisites) for distribution details.

**2. Clone the repository and install both products.** If you already have
the checkout, skip the first two commands and run the installer from its root:

```sh
git clone https://github.com/strozynskiw/bonsai.git
cd bonsai
scripts/desktop.sh install
```

The installer builds the optimized agent and GUI with locked dependencies,
and installs the pinned Tauri build tool automatically when needed. The first
release build can take several minutes; later builds reuse compiled dependencies.

| Installed component | Location |
| --- | --- |
| Agent CLI, including browser UI | `~/.local/bin/bonsai` |
| macOS desktop app | `~/Applications/Bonsai.app`, or `/Applications/Bonsai.app` when replacing an existing copy there |
| Linux desktop app | `~/.local/bin/bonsai-desktop`, with an application menu entry |

Linux source installs use the system WebKitGTK libraries and do not need
FUSE. Installed copies run without Rust or the source checkout.

**3. Put the installed CLI on your PATH.** Run this in the current terminal,
and add the same line to your shell startup file (`~/.zshrc` or `~/.bashrc`)
so it also applies to new terminals:

```sh
export PATH="$HOME/.local/bin:$PATH"
command -v bonsai
bonsai --version
```

`command -v bonsai` should show the copy in your home directory's
`.local/bin`. Installation paths can be overridden with `BONSAI_INSTALL_DIR`
and, on macOS, `BONSAI_APP_DIR`; see the [desktop guide](docs/desktop.md).

### Open a project and work in the UI

Start in the project you want the agent to work on. Run the terminal UI once
to complete provider/model authorization, exit it, then open the desktop app:

```sh
cd /path/to/your-project
bonsai       # first run: complete provider setup, then exit
bonsai ui    # open this project in the desktop app
```

To use the browser UI in that project instead:

```sh
bonsai web
```

The browser opens through a one-time sign-in link. Keep that terminal running;
press `Ctrl+C` to stop the browser UI's server. The installed desktop app runs
independently of the terminal; closing a workspace window stops its server.
You can also open the desktop app from the macOS Applications folder or the
Linux application menu and choose a project folder.

In either UI:

1. In **Mission control**, describe a task under **New agent**.
2. Choose **Code** to make changes or **Plan** to draft a plan, select the
   model and isolation mode, and start with **Ask** approval level.
3. Click **Start** and open the agent's session to follow its work and send
   follow-up instructions. More agents can run or queue alongside it.
4. Answer permission prompts in **Needs you** and review the resulting diffs.
   For agents in isolated worktrees, choose **Merge**, **Keep branch**, or
   **Discard** when their work is finished.

The **Needs you** count includes approvals and questions across the workspace.
Click it to open the inbox without losing your chat draft. Press `[` or `]`
outside a text field to move between requests, then Tab to a decision.
When **Allow once** is available, look under **More options** for matching,
session or project rules offered by that request.
Use **Settings → Notifications** for optional background alerts. Browsers
can delay them when a tab is asleep.

To explore another approach, choose **Fork…** in the chat context or
**Review**, or search for **Fork session** in the command palette. Pick a
message and click **Create fork**. The new chat keeps everything before that
message and opens in **Ask** mode. **Open parent** takes you back.

Forks require an idle session in a trusted Git project on macOS or Linux.
The new worktree copies the **current project checkout**, including local
changes. It excludes unmerged changes in other worktrees. Choosing an older
message changes how much conversation you copy, without rolling back files.

To undo a turn, open **Rewind…** in **Review**, the chat's run context, or
the command palette. Choose a saved message to return to the point just
before it, then choose **Conversation**, **Files**, or **Files and conversation**.
Stop foreground and background work first. File restoration checks for conflicts
and keeps unrelated edits; usage, goals, plans and todos stay unchanged. If
the result cannot be confirmed, use **Check rewind result** to check the
same request before continuing. Checkpoint rewind is available on macOS and
Linux.

In a chat, use **Attach**, paste a screenshot, or drop images onto the
composer. PNG, JPEG and WebP are supported with a vision model: up to four
static images, 5 MiB each and 10 MiB per message. Click a sent thumbnail to
open the original. Unsent attachments stay with their chat while you switch
sessions; closing or reloading the page clears unsent drafts.

In **Settings → Appearance**, choose **System**, **Light**, or **Dark**.
Use **Text size** to enlarge messages, code and controls together. **Density**
adjusts spacing separately. These choices are saved locally for this UI address.

### Build and run the optimized GUI without installing

After installing the prerequisites above, work from the Bonsai checkout.
For first-time provider setup, run `cargo run --release` once and exit the
terminal UI. Then build and launch the GUI:

```sh
cargo run --release ui
```

This builds the optimized CLI **and** desktop app, then opens the checkout
folder in that GUI. It runs in the foreground; `Ctrl+C` stops it. To use the
optimized browser UI from the checkout, run `cargo run --release web`.

For faster optimized rebuilds while developing on another project, use
`scripts/desktop.sh dev --fast /path/to/your-project`. See
[Development](#development) for debug builds and checks.

### Update a source installation

From your Bonsai checkout:

```sh
git pull --ff-only
scripts/desktop.sh install
```

Re-run the installer after your own Rust or UI changes too: the UI assets
are compiled into the CLI. For prebuilt downloads, Homebrew desktop installs,
native bundles, and platform notes, see [docs/desktop.md](docs/desktop.md).

## Get started

Launch Bonsai inside a version-controlled project:

```sh
cd your-project
bonsai
```

Complete the first-run provider setup, then describe the task in plain
language. For example:

```text
Find the cause of the failing authentication test, fix it, and run the
relevant checks.
```

Use `Tab` to switch between coding and planning. Common commands include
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

Resume the latest session:

```sh
bonsai -c
```

Delegate a task from another agent and get one small JSON object back
(`bonsai --help` has a "For agents" section):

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
| ![first-run credential setup with a one-key skip option](.github/assets/screenshot-onboarding.png) | ![the model picker with provider, model, and reasoning panes](.github/assets/screenshot-models.png) |

`/settings` groups related controls, with budgets and session alerts collapsed
until needed:

![grouped settings with theme under Appearance](.github/assets/screenshot-settings.png)

`Tab` switches to the planning agent: it explores the repository, asks before it
commits to an approach, and drafts the plan on a canvas beside the chat.

| Plan canvas | The planner asking a design question |
| --- | --- |
| ![the planning agent's plan canvas, with sections drafted from the codebase](.github/assets/screenshot-plan.png) | ![the planner asking a clarifying question with three options](.github/assets/screenshot-plan-question.png) |

## Documentation

Full guides and reference documentation are at
**[docs.bonsaicode.ai](https://docs.bonsaicode.ai)**.

- [Getting started](https://docs.bonsaicode.ai/getting-started.html)
- [Providers and models](https://docs.bonsaicode.ai/providers.html)
- [Configuration](https://docs.bonsaicode.ai/configuration.html)
- [Tools and language intelligence](https://docs.bonsaicode.ai/tools.html)
- [Safety and permissions](https://docs.bonsaicode.ai/security.html)
- [Headless mode](https://docs.bonsaicode.ai/headless.html)
- [Editors (ACP)](https://docs.bonsaicode.ai/acp.html)
- [Development](https://docs.bonsaicode.ai/development.html)

The documentation source also lives in [`docs/`](docs/README.md).

## Development

For an optimized desktop app and agent installation, use the [UI guide](#ui).

Requires current stable Rust/Cargo, Git, and a C compiler/linker (on macOS,
install the Xcode Command Line Tools with `xcode-select --install`). The web
UI is embedded in the Rust binary; it needs no Node.js or frontend build step.
Cargo automatically minifies the JavaScript and embeds precompressed assets in
every profile. Source modules stay readable in `src/server/ui/assets/`. Use
current stable Rust (the asset compiler requires Rust 1.98 or newer).

```sh
git clone https://github.com/strozynskiw/bonsai.git
cd bonsai
cargo build --locked
```

Run the checkout without installing it:

```sh
cargo run --locked            # terminal UI
cargo run --locked -- web     # browser UI
cargo run --locked -- ui      # debug CLI + GUI for faster recompilation
```

Complete provider authorization in the terminal UI first; the browser and
desktop app use the same provider settings.

These commands open the current directory. To work on another project, use
the helpers from this checkout:

```sh
scripts/desktop.sh web /path/to/your-project
scripts/desktop.sh dev /path/to/your-project
```

Add `--fast` before the project path for an optimized, incremental development
build. Re-run after changing Rust or the embedded UI assets; there is no hot
reload. Desktop builds also need the [native prerequisites](docs/desktop.md#build-from-source).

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

To install the optimized desktop app and CLI together, follow
[Install the optimized desktop app and agent](#install-the-optimized-desktop-app-and-agent).

### Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
.agents/skills/verifier-web/checks/run.sh   # UI module checks; Node.js 20+
bash .agents/skills/verifier-web/checks/compiled.sh # same checks on Cargo's optimized modules
```

See the [development guide](docs/development.md) for
architecture, contribution, build, test, and release details.

## License

[MIT](LICENSE)
