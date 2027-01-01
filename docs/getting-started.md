# Getting started

## Install

[Install **Bonsai Desktop**](desktop.md#install) for a native app with its own
agent. Open **Bonsai**, choose a project, [review workspace trust](desktop.md#workspace-trust)
and connect a provider. The app runs the agent in the background and stops
it when you quit.

For the **terminal, browser or editor**, install just the CLI. Its single
executable includes the agent and the browser UI. Run `bonsai` for the
terminal or `bonsai web` for the browser. You can [install both](distribution.md)
and share your project history.

On Debian and Ubuntu, [add the APT repository](apt.md#add-the-repository)
once. Choose `sudo apt install bonsai-cli` for the terminal or
`sudo apt install bonsai-desktop` for the graphical app. To install Desktop
without a terminal, open the [downloaded DEB](desktop.md#install) in your
software installer.

### Homebrew

Choose either command or run both. Each package includes its own agent.

**Desktop on macOS 13 or later**

```sh
brew install --cask strozynskiw/bonsai/bonsai-desktop
```

Open **Bonsai** from Applications. The cask installs the same app as the
[direct download](desktop.md#install). Gatekeeper may block releases
without Apple notarization.

**CLI on macOS or Linux**

```sh
brew install strozynskiw/bonsai/bonsai
```

After installation, run the [quick checks](#quick-checks) or start
`bonsai` in your project.

### Install the CLI

Choose [Homebrew](#homebrew), [APT](apt.md) or one of the methods below.

**Standalone installer** — no Rust toolchain required. The installer
selects the newest published CLI release, including prereleases, detects your
platform, and verifies the download against the release's Ed25519-signed
manifest. It installs to `~/.local/bin` by default.

```sh
curl -fsSL https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.sh | sh
```

Open a new terminal so your shell picks up the installation directory.
If you already installed Bonsai through Homebrew or Cargo, check
`command -v bonsai` and `bonsai --version` to see which copy you are running.

**From source** — with a recent stable Rust toolchain, build the current
`master` branch using Cargo.

```sh
cargo install --git https://github.com/strozynskiw/bonsai.git --locked bonsai
```

To reinstall from source when the package version hasn't changed, add
`--force` before `bonsai`.

**Choosing a specific version** — copy a CLI tag from
[GitHub Releases](https://github.com/strozynskiw/bonsai/releases), including
the leading `v`. Replace `vX.Y.Z` with that tag in either option below.

- For the binary installer, replace `| sh` with `| BONSAI_VERSION=vX.Y.Z sh`.
  Set `BONSAI_INSTALL_DIR` on the same `sh` command to change the destination.
- For a source build, insert `--tag vX.Y.Z` before `--locked`.

Bonsai is developed and tested on macOS 13+ (Apple Silicon and Intel) and Ubuntu
22.04+ (x86-64 and arm64); other glibc distributions are best effort. Windows is
a [preview](#windows-preview). Musl Linux, BSD, and 32-bit systems are not
supported. Prebuilt binaries cover macOS (Apple Silicon and Intel) and Linux
glibc (x86-64 and arm64).

### Windows (preview)

Windows needs Bonsai 0.13.1 or later. For an older version the installer stops
with a message that there is no build for your system.

> **There is no sandbox on Windows.** A command that runs can change any file
> you can change, and can use the network. Bonsai asks before risky commands,
> also at `auto-accept`, but nothing limits a command after you approve it. Do
> not use `yolo` there.

You need [Git for Windows](https://gitforwindows.org), because Bonsai runs
commands in the Bash that comes with it. Then run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/strozynskiw/bonsai/master/install.ps1 | iex
```

It checks the same signature and checksums as on other systems, installs to
`.local\bin` in your user folder and adds that folder to your `PATH`. Open a new
terminal afterwards. `bonsai update` and automatic updates work too. On Windows
for ARM the x86-64 build runs by emulation.

If you want the sandbox, use Bonsai in
[WSL 2](https://learn.microsoft.com/windows/wsl/install) instead. Install
Bubblewrap there with `sudo apt install bubblewrap`, then the
[Linux CLI](#install-the-cli) 0.13.1 or later. Keep projects in your
Linux home folder rather than under `/mnt/c`.

Other limits of the preview:

- `/rewind` and `/fork` are missing in 0.13.1. Use Git to return to an earlier
  state.
- In 0.13.1, shell commands hang when you use Bonsai [in an editor](acp.md). Use
  the terminal or the browser.
- In 0.13.1, Bonsai cannot use programs that ask questions or fill the screen.
  It starts them, but never sees their output.
- There is no Desktop app.
- [Automatic web reads](sandbox.md#first-network-request) stay off, because
  they need a sandbox that blocks the network.
- Commands use Bash syntax, not PowerShell or `cmd`.

Bonsai's tests run on Windows too. Few people have used it
for daily work yet, so please
[report problems](https://github.com/strozynskiw/bonsai/issues).

### Quick checks

```sh
bonsai --version
bonsai --help
bonsai help web
bonsai completions bash > bonsai.bash   # also: zsh, fish
```

### Staying up to date

For Desktop, [update the app and its bundled agent](desktop.md#update).
For Homebrew installs, use `brew upgrade --cask bonsai-desktop` for Desktop
or `brew upgrade bonsai` for the CLI.

Use [APT](apt.md#update) for either Debian package. The packaged CLI
skips background updates and `bonsai update` shows the APT command.
For the standalone signed CLI, a background task at TUI startup checks
for a newer signed release (at most one real lookup per 20 hours), verifies
it through the same Ed25519 manifest → archive → binary hash chain as the
installer, and atomically stages the new binary. The running process is
never hot-swapped — the status line shows *"updated to vX — restart to
apply"*.

The first launch after an update opens **What's new** with a few highlights.
The terminal, browser and Desktop share one record, so each release is shown
once. Reopen it with `/whats-new`, or from **Settings → Project → About** in
the browser and Desktop. New installs skip it.

- **On demand** — `/update` inside the TUI (checks and installs in the
  background, reports the outcome in the chat), or `bonsai update` from the
  CLI (`--check` reports without installing). Both ignore the 20-hour
  interval but honor every safety gate.
- **Safety gates** — source/dev builds never self-replace; neither does a
  binary that no longer hashes to its own signed manifest. Homebrew-managed
  and non-writable installs degrade to a notice telling you what to run
  instead.
- **Config** — `[update]` in `config.toml`: `mode = "auto"` (default) |
  `"notify"` (surface, don't install) | `"off"`; `pin = "X.Y.Z"` holds a
  deliberate downgrade — newer releases are surfaced but not installed. See
  [Configuration](configuration.md#the-schema).

## First run

For the desktop app or browser, see [Run](desktop.md#run).
For the terminal, launch `bonsai` inside the project you want to work on. A new
installation shows two screens, then you type:

1. **Connect a provider.** Pick one and sign in with an API key, an endpoint,
   an environment variable or the Codex cache, or set up a local model server.
   Credentials go to a protected file (`$BONSAI_HOME/credentials`, `0600` in a
   `0700` directory); `Ctrl+P` on the sign-in form chooses the OS credential
   store or this session only.
2. **Choose what this project may do.** Trust the workspace or keep it
   restricted. Project config, MCP servers, hooks, skills, agents, and steering
   files stay inactive until you grant trust. Bonsai applies your choice
   when idle and keeps your chat and draft. To reconsider a restriction,
   run `bonsai trust` in the project folder. See
   [Security model](security.md#workspace-trust). The same screen shows the
   sandbox, autonomy and model in use, and **Sandbox and autonomy** changes the
   first two before you start. The [sandbox](sandbox.md) is on wherever the host
   supports it.

To send a first message from your shell, put a multi-word request in quotes.
For example, `bonsai "explain how the tests run"` sends your message after
setup and keeps the terminal open. Use `bonsai -c 52 "run the tests again"`
to continue a specific session. Dismissing setup keeps the message as a draft.

You can also type first. A task sent before a provider is connected waits in
the composer while the provider list is open, and is sent once you are
connected. Closing the list keeps the text.

Press `S` on the first screen to skip setup for good. A workspace awaiting a
trust decision stays restricted and can prompt separately the next time you
launch Bonsai. Press `Esc` to put a screen off until the next launch. Change
everything later with `/authorize`, `/model`, `/sandbox`, `/autonomy` and
`/settings`. Existing installations keep their configuration.

## Your first task

With a provider connected, just type. A few things worth knowing on day one:

- **Modes.** `Shift+Tab` switches between the coding agent and the
  read-only plan mode; `/review` starts a read-only code review. See
  [Agents and modes](agents.md).
- **Approvals.** At the default `balanced` autonomy, the routine dev loop
  (builds, tests, formatters, `git commit`) runs unprompted, while pushes,
  deletes, installs, and network access stop for you. `/autonomy` changes the
  level; every prompt offers allow-once / session / project / deny / never
  (persistent per-project deny). See
  [Autonomy and permissions](autonomy-and-permissions.md).
- **Files.** Reference files in the composer with `@path` mentions. The agent
  must read a file (this session) before it may edit it.
- **Local docs in Plan mode.** Include `@{/absolute/path/to/docs}` in your
  prompt to let Plan mode list, search, and read that directory for the turn.
  The braces support paths with spaces. Include the mention again in a later
  turn to renew access.
- **Model switching.** `/model` opens the picker; single-letter shortcuts
  (`/f`) can be bound to model + effort combinations. Switch mid-conversation
  freely — the transcript stays. See [Models](models.md).
- **Session resume.** Every session persists. `bonsai -c` resumes the latest
  one from the shell; `/resume` picks one interactively.
- **Help.** `/settings` shows the main runtime preferences; `/doctor` checks
  the local runtime; `/ctx` explains where your context window is going.

## Where bonsai keeps things

| Path | Contents |
| --- | --- |
| `$BONSAI_HOME` (default `~/.bonsai`) | Everything user-global below |
| `$BONSAI_HOME/bonsai.db` | SQLite: sessions, transcripts, settings, permissions, usage ledger |
| `$BONSAI_HOME/config.toml` | Global [configuration](configuration.md) layer |
| `$BONSAI_HOME/credentials/` | Protected-file credential store |
| `$BONSAI_HOME/{agents,skills,themes,memory,providers,models}/` | Global [resources](configuration.md#resource-directories) |
| `$BONSAI_HOME/backups/` | Automatic pre-migration database snapshots |
| `<project>/.bonsai/` | Project config, resources, and git-trackable [memory](memory.md) |

## Next steps

- Work faster and spend less: [Best practices](https://bonsaicode.ai/#best-practices).
- Wire it into CI: [Headless mode](headless.md).
- Use it from your editor (Zed, VS Code): [Agent Client Protocol](acp.md).
- Ask [Goose to review a staged patch offline](external-review.md#review-with-goose).
- Understand the safety model: [Autonomy and permissions](autonomy-and-permissions.md),
  [Sandbox](sandbox.md), [Security model](security.md).
- Extend it: [Configuration](configuration.md), [Skills](skills.md),
  [Hooks](hooks.md), [MCP servers](mcp.md).
