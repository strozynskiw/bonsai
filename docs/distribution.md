# Distributing Bonsai

Bonsai has two installers. Choose the **CLI** for terminal, browser and
editor workflows or **Bonsai Desktop** for the native app. Both include the
agent. Install either one first and add or remove the other later.

| What I want | What I install | What runs |
| --- | --- | --- |
| Terminal, scripts, CI or an editor | [CLI only](getting-started.md#install-the-cli) | `bonsai` runs the agent directly. Headless mode and ACP use the same executable. |
| Browser UI | CLI only | `bonsai web` serves the embedded UI until the user stops it. |
| Native app | [Bonsai Desktop](desktop.md#install) | The app starts its own agent for each open folder and stops its agents on quit. |
| Both interfaces | Both, in either order | `bonsai ui` hands the folder to the installed app. Desktop always uses its own agent. |

The [Bonsai website](https://bonsaicode.ai/#install) lists the available
installers from [GitHub Releases](https://github.com/strozynskiw/bonsai/releases).
[Homebrew](getting-started.md#homebrew) offers the Desktop cask on macOS
and the CLI formula on macOS and Linux. The docs site serves the
[APT repository](apt.md) for Debian and Ubuntu under `/apt/`.

## Keep the agent internal

Build the Rust engine from one source tree. Ship it as `bonsai` for terminal
users and as a private `bonsai-agent` beside the Desktop code. Keep one
version and release tag for both interfaces. The desktop shell and its helper
must match exactly because they share a private startup protocol and the
helper serves the interface. An unrelated CLI on `PATH` cannot replace it.

Installing both costs one extra copy of the binary. In return, updating the
CLI cannot break the app's startup protocol, and uninstalling Desktop leaves
terminal scripts working. Neither installer registers a login service.
Revisit a persistent service only if work must survive quitting every client.

This follows the separate terminal installation documented by
[Claude Code](https://code.claude.com/docs/en/desktop-quickstart).
[OpenCode](https://opencode.ai/product) also separates the terminal and
desktop choices and offers Linux packages by architecture.

## Share user data

Use the same Bonsai home for history, saved provider connections and
per-project trust. Keep the existing workspace lock. Only one server can
own a given folder, so stop `bonsai web` before serving the same folder
from Desktop. Users can [grant or revoke trust](desktop.md#workspace-trust)
and connect a provider in the app. A browser or editor connection cannot grant trust.

Updates replace only files owned by that installation. Uninstall preserves
the user profile. The shared database still couples versions. Before shipping
a schema change, test upgrades from the previous release with both interfaces
installed and document the [backup and recovery path](compatibility.md).
An older executable may require a matching database backup.

## Release together, install independently

Each tag builds the CLI archives for glibc Linux and macOS, Desktop disk
images for macOS and two Debian packages per Linux architecture. The
[CLI installer](https://github.com/strozynskiw/bonsai/blob/master/install.sh)
uses the signed CLI manifest. APT uses the same qualified Linux executable
and adds shell completions. Direct downloads and APT use identical DEBs.
See [release setup](development.md#publishing-apt-on-the-docs-site)
and [Desktop release checks](desktop.md#verify-a-public-release).

| Linux package | Executables it owns | GUI libraries |
| --- | --- | --- |
| `bonsai-cli` | `/usr/bin/bonsai` | None required |
| `bonsai-desktop` | `/usr/bin/bonsai-desktop` and `/usr/lib/bonsai-desktop/bonsai-agent` | GTK and WebKitGTK |

Neither package depends on the other. There is no separate agent package
to select or update. APT replaces only the selected package during a
targeted upgrade. The app always uses the helper from its own package.

## Acceptance checks

- **CLI only** — install on a headless machine, run a mock task and start
  `bonsai web`. Check that no desktop app or always-on daemon was installed.
- **Desktop only** — start from the launcher with a fresh profile and no CLI.
  Cancel once, open restricted, connect a provider, edit and review a file,
  change trust in both directions and quit. Check for surviving agents.
- **Both** — test both installation orders and update each independently.
  Open a folder from `bonsai ui`. Confirm that trust and history carry over,
  the private helper stays paired and removing either interface leaves the
  other working. Include a CLI earlier on `PATH` with a different version.
