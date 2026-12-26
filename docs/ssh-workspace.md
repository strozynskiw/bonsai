# A Linux workspace over SSH

Use this terminal pilot when your clone, build tools and model gateway
already live on a Linux host. The [launcher](../examples/ssh_workspace.py)
runs there. Your laptop needs an SSH client. The host needs Python 3.10+,
Git, the Linux CLI, a sandbox backend and an OpenAI-compatible gateway
on its loopback interface. Use one private Linux account per untrusted
project. A directory name cannot isolate processes sharing an account.

## Set up the host

1. Connect with `ssh -a -x -o ClearAllForwardings=yes -t orchard`. Substitute
   your own SSH host. Authenticate normally and check the host key.
2. [Install the CLI](getting-started.md#install-the-cli) on the host. Run
   `bonsai doctor` from outside the clone and check sandbox support. Install
   the reviewed launcher outside the project, for example in
   `~/.local/bin/ssh_workspace.py`. Use an ordinary Git clone with its own
   `.git` directory. Get its physical path with `pwd -P`.
3. Review the installed binary and record its digest with
   `sha256sum "$(command -v bonsai)"`. Save the following profile outside the
   project as `~/orchard.json`. Replace the paths, digest, gateway port and
   model. Run `chmod 600 ~/orchard.json`.

```json
{
  "project": "/home/grower/src/orchard",
  "binary": "/home/grower/.local/bin/bonsai",
  "sha256": "replace with the installed binary digest",
  "port": 8101,
  "model": "mock-model"
}
```

## Start and resume

In Bash on the host, use a short-lived gateway token for this login.
The gateway controls expiry. Keep the token out of the profile, shell
history and project. The launcher passes it through the connection's
environment reference. It loads no project `.env` and forwards no SSH agent.

```bash
read -rs -p 'Gateway token ' OPENAI_COMPATIBLE_API_KEY
printf '\n'
export OPENAI_COMPATIBLE_API_KEY
exec python3 -I "$HOME/.local/bin/ssh_workspace.py" "$HOME/orchard.json"
```

Review workspace trust. Pick `/model openai-compatible:mock-model` (use
your model name), leave approvals at **Ask**, and check the sandbox status.
Try `Write fruit.txt with the word pear`. Inspect the proposed change,
approve it once and check `!git status --short`. Mention the file with
`@fruit.txt`. Quit, reconnect with a fresh token and choose `/resume`.
Check that the edit is still present and the conversation continues.

## What stays on the host

- The CLI reads the profile once and executes the same open binary it
  hashed. After an upgrade, review the new build and update the digest.
  Trust the account administrator and the installed launcher. A digest
  alone does not establish who built the binary.
- The terminal, Git operations, file mentions, checks, worktrees and
  artifacts all use host paths. No client folders, clipboard, display
  or credential socket are mounted. Transfer files separately if needed.
  Project context and tool results still go to the selected model.
- `~/.bonsai-ssh/` separates state by physical path, Git directory identity
  and gateway port. Changing the port selects a different history. Cargo
  dependency and target directories also vary with architecture, CLI
  digest and the top-level `Cargo.toml` and `Cargo.lock` contents at launch.
  Cargo still checks its own build fingerprints. Reconnect after lock
  changes to start using the new cache. Plan for disk use on the host.
- This is a foreground terminal. A disconnect can interrupt work.
  Resume a saved conversation explicitly. No listener or hosted runner
  is installed by the launcher.
