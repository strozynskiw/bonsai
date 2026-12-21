# Bonsai on Debian and Ubuntu

Use one Bonsai repository for the terminal and the desktop. Install either
interface or both. Each includes the agent it needs.

| Package | What you get | How to start |
| --- | --- | --- |
| `bonsai-cli` | Terminal, headless mode, browser UI, editor integration and shell completions | Run `bonsai` or `bonsai web` in a project |
| `bonsai-desktop` | Native app with its own background agent | Open **Bonsai** from the app menu and [choose a project](desktop.md#run) |

The repository supports amd64 and arm64 with APT 2.4 or newer, including
Debian 12 and Ubuntu 22.04. Desktop requires a graphical session. For a
terminal-free install, open the [Desktop DEB](desktop.md#install) with your
software installer. Downloading a DEB alone leaves your repository settings
unchanged.

## Add the repository

Check the [Bonsai install page](https://bonsaicode.ai/#install) for the APT
option. Until the first signed packages are published, use the
[direct downloads](getting-started.md#install). If the download or checksum
below fails, stop before installing anything.

Run this once on each machine with `curl` and `ca-certificates` installed.
The checksum pins the repository address and public signing key. APT uses the
embedded [Signed-By](https://manpages.debian.org/bookworm/apt/sources.list.5.en.html)
key only for this source.

```sh
(
  set -e
  source_file=$(mktemp)
  trap 'rm -f "$source_file"' EXIT
  curl -fsSL https://docs.bonsaicode.ai/apt/bonsai.sources -o "$source_file"
  echo "5556aafa4df21301cee600ec0bc297545d88f8c503aadf093390969ac9e2495e  $source_file" | sha256sum -c -
  sudo install -m 0644 "$source_file" /etc/apt/sources.list.d/bonsai.sources
  sudo apt update
)
```

The [archive key](https://github.com/strozynskiw/bonsai/blob/master/packaging/bonsai-archive-keyring.asc)
has fingerprint `7361 FDDC CD0D CF4C 9AD6 BC76 0005 C355 6F4C 65AC`.

## Install

Choose one command, or run both.

```sh
sudo apt install bonsai-cli
sudo apt install bonsai-desktop
```

If you used the shell installer or Cargo before, run `type -a bonsai`.
An older copy in `~/.local/bin` or `~/.cargo/bin` can take precedence over
`/usr/bin/bonsai`. Verify the system copy with `/usr/bin/bonsai --version`
before retiring the old one. For Desktop, remove any old [user launcher](desktop.md#uninstall)
that would open a previous build.

## Update

Normal system upgrades include installed Bonsai packages. To update just
one, finish active work, close that interface, run `sudo apt update` and
choose the matching command. Restart it afterwards.

```sh
sudo apt install --only-upgrade bonsai-cli
sudo apt install --only-upgrade bonsai-desktop
```

`bonsai update` directs packaged CLI users to APT. Desktop updates its UI
and private agent together. Use `apt-cache policy bonsai-cli bonsai-desktop`
to check installed and available versions. Both interfaces share your
history, connections and workspace trust. Check [database compatibility](compatibility.md#automatic-upgrade-backup-and-rollback)
before going back to an older version.

## Remove

Remove either package without affecting the other or your Bonsai profile.

```sh
sudo apt remove bonsai-cli
sudo apt remove bonsai-desktop
```

Keep the source while you want updates for either package. To stop receiving
Bonsai packages entirely, remove the source and its embedded key.

```sh
sudo rm /etc/apt/sources.list.d/bonsai.sources
sudo apt update
```
