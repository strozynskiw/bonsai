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
  OpenRouter, and compatible endpoints.
- **Real coding tools** — structured file edits, shell and PTY execution, Git,
  diagnostics, web access, todos, plans, and background tasks.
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

### Desktop app and web UI (preview)

`bonsai web` opens the built-in web UI in your browser; `bonsai ui` opens the
current folder in the desktop app, which installs separately:

```sh
brew install --cask strozynskiw/bonsai/bonsai-desktop
```

Both use the installed CLI as their engine. Downloads for macOS and Linux,
updates and build steps are in [docs/desktop.md](docs/desktop.md).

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

Requires current stable Rust/Cargo, Git, and a C compiler/linker (on macOS,
install the Xcode Command Line Tools with `xcode-select --install`). The web
UI is embedded in the Rust binary; it needs no Node.js or frontend build step.

```sh
git clone https://github.com/strozynskiw/bonsai.git
cd bonsai
cargo build --locked
```

Run the checkout without installing it:

```sh
cargo run --locked            # terminal UI
cargo run --locked -- web     # browser UI
cargo run --release ui        # builds and starts the optimized CLI + GUI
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

### Install this checkout locally

Install an optimized development CLI, including its web UI:

```sh
cargo install --path . --locked --profile fast --force
bonsai --version
```

Cargo installs into `$CARGO_HOME/bin` (normally `~/.cargo/bin`); ensure that
directory is on `PATH`. Re-run the install command to pick up local changes.
Omit `--profile fast` for the standard release build, or use `--debug` for a
debug installation. `--force` replaces an earlier Cargo-installed copy.

To build and install the native desktop app and its matching CLI:

```sh
scripts/desktop.sh install
export PATH="$HOME/.local/bin:$PATH"   # add to your shell config once
bonsai ui
```

That helper puts the CLI in `~/.local/bin` (override with
`BONSAI_INSTALL_DIR`) and keeps the previous CLI as `bonsai.previous`. Put
that directory first on `PATH` when using this installation. It builds both
release binaries and installs the Tauri build tool automatically if needed.
Installed copies run without Rust or the source checkout. Linux installs
include an application menu entry and use the system WebKitGTK libraries.
On macOS, `BONSAI_APP_DIR` overrides the app installation directory. App locations
and platform prerequisites are covered in the [desktop guide](docs/desktop.md).

### Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
.agents/skills/verifier-web/checks/run.sh   # UI module checks; Node.js 20+
```

See the [development guide](docs/development.md) for
architecture, contribution, build, test, and release details.

## License

[MIT](LICENSE)
