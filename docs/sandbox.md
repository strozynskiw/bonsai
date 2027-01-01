# Command sandbox

The sandbox is an **enforcement floor** independent of autonomy and
permission rules: autonomy decides whether a command may run without asking;
the sandbox decides what that spawned command can physically do if it runs.
It confines **writes** to approved roots and (by default) **denies network
egress**. Reads stay broad so toolchains can inspect SDKs and system files —
protecting secret reads is [redaction](security.md#redaction)'s job.

The sandbox confines only the child command, never the bonsai process itself
(which must keep writing `~/.bonsai`). It is independent of `yolo`: enabling
yolo does not turn the sandbox off; leaving confinement is always an explicit
`/sandbox off`.

## Backends

| Platform | Backend | Mechanics |
| --- | --- | --- |
| macOS | Seatbelt | `/usr/bin/sandbox-exec -p <profile>` with a generated SBPL profile: allow default, deny `file-write*` except the writable roots (+ `/dev/null`, `/dev/tty`, pty devices), optionally deny `network*`. `sandbox-exec` execs into the shell, so process-group signals reach the real child. |
| Linux | Bubblewrap | `/usr/bin/bwrap --unshare-all --die-with-parent --ro-bind / /`, re-binding each writable root read-write; network allowed only by adding `--share-net`. A **startup probe** actually spawns a bwrap sandbox to confirm namespace creation works; a second probe checks whether network isolation is supported (containers often block it, degrading to "network deny unenforced" with a visible warning). |
| Linux without a working Bubblewrap | Landlock | Bonsai starts itself as a helper that gives up its own write rights with [Landlock](https://docs.kernel.org/userspace-api/landlock.html) (Linux 5.13 or newer), keeps them for the writable roots, and then becomes the shell. A startup probe runs this once. If the rules cannot be applied, the command does not run. It leaves [some gaps](#landlock-fallback). |
| Windows | none | Commands run with all your rights. Bonsai asks as it does without a sandbox, so Bash `auto-accept` keeps the prompts of `balanced`. See the [Windows preview](getting-started.md#windows-preview). |
| Other | none | `/sandbox on` reports that no backend is available. Autonomy and permission rules still apply, but no OS confinement is claimed. |

### WSL

WSL lets Linux programs start Windows programs, which would run outside the
sandbox. Under Bubblewrap Bonsai hides the connection for this (`/run/WSL`), so
programs like `cmd.exe` and `explorer.exe` do not start in a sandboxed command.
Landlock cannot hide it. Install Bubblewrap in WSL, for example with
`sudo apt install bubblewrap`, and check the result with `bonsai doctor`.

### Landlock fallback

Bubblewrap stays the first choice. Landlock takes over when `bwrap` is not
installed or cannot create namespaces, which is common in containers. Writes
are limited to the same roots. The rest depends on the kernel:

| Linux | What Landlock adds |
| --- | --- |
| 5.13 | Creating, writing, deleting and renaming files outside the roots is blocked. Moving files between folders fails everywhere, even inside the project. |
| 5.19 | Moving files between folders inside the roots works. |
| 6.2 | Emptying a file outside the roots with `truncate` is blocked too. |
| 6.7 | TCP connections and listening on TCP ports are blocked. |
| 6.12 | Signals to processes outside the sandbox and connections to their abstract sockets are blocked. |
| 7.2 | UDP is blocked as well. |

Some things stay possible on every version, unlike with Bubblewrap:

- Changing the mode, owner, times or attributes of your own files outside the
  roots.
- Network traffic that is neither TCP nor UDP. Before 7.2 this includes UDP
  and therefore name lookups.
- Seeing other processes.

Bonsai therefore treats Landlock as a second line of defense, not as a reason
to ask less. Bash `auto-accept` keeps the prompts of `balanced`, and features
that need a complete network block stay off: automatic public reads and
downloads, read pipelines and network exceptions. The marker below the input
says `landlock TCP blocked`, or `landlock net unenforced` before 6.7, and `/doctor`
shows a warning that names the backend.

## Writable roots

Resolved once at startup, canonicalized and de-duplicated:

1. **The project root.**
2. **A private per-session temp directory** (a fresh `bonsai-session-*`
   tempdir), exported to children as `$TMPDIR`, `$TMP`, and `$TEMP` — so
   concurrent sessions never share scratch space. npm, XDG, pip, and Go build
   caches are redirected below it (`npm_config_cache`, `XDG_CACHE_HOME`,
   `PIP_CACHE_DIR`, `GOCACHE`).
3. **Shared dependency stores** that cannot be cleanly overlaid:
   `CARGO_HOME` (default `~/.cargo`) and an explicitly configured
   `GOMODCACHE`. This is the deliberate compatibility exception to
   per-session cache isolation — cargo and go mix immutable dependencies
   with resolver locks in one directory. **rustup stays read-only**, so
   toolchain installation requires an approved sandbox escape.
4. Extra roots from `BONSAI_SANDBOX_WRITABLE_ROOTS` (colon-separated) and
   `writable_roots` in the `[sandbox]` [config section](configuration.md)
   (unioned).

## Network policy

Setup, `/settings`, `/mode`, `/sandbox` and **Run details → Activity** in a
loaded browser chat show the limits in effect. The terminal status line
shows the command limit. A saved preference like `auto` can have a different
effect on different machines.

- **commands offline · web tools blocked** means project commands cannot
  connect by default. Bonsai also blocks WebFetch and WebSearch. This is
  how `auto` and `deny` work with Seatbelt or network-isolating Bubblewrap.
  The same status names eligible localhost reads and configured, selected
  HTTPS reads that Bonsai can handle on behalf of a command. Permission
  rules still apply. The shell stays offline when Bonsai handles the read.
- **landlock TCP blocked** means other command traffic can still pass.
  **net unenforced** means this backend cannot block command traffic.
  In both cases an active sandbox still blocks the web tools.
- **network allowed**, **sandbox off** or **no sandbox** means the sandbox
  permits network access for both. Command permissions and domain rules
  still apply.

These limits cover project commands and web tools. Bonsai still contacts
the model provider. A specific approved exception does not change the default.

### First network request

With a full network block available, the difference between `auto` and
`deny` is how Bonsai handles an eligible request.

| Network setting | Project commands | First eligible public request |
| --- | --- | --- |
| `/sandbox net auto` | Blocked | Automatic at `auto-accept` and `yolo` in a trusted, interactive workspace |
| `/sandbox net deny` | Blocked | Requires approval at every autonomy level |
| `/sandbox net allow` | Network enabled | Ordinary command permissions apply |

New sessions without a saved or configured policy start in `auto`. Existing
saved network choices keep their meaning. To try the new behavior without
changing your preference, use `/sandbox net auto --temporary` and check
`/autonomy status`. Switching between `auto` and `deny` invalidates previous
exceptions even though the OS network block stays active.

Under those automatic conditions, `curl -I https://doc.rust-lang.org/book/` can run immediately.
Bonsai performs the [anonymous read](autonomy-and-permissions.md#narrow-approvals)
itself, including the same site's robots check. It never gives a shell process
network access for this decision, even if the request asks to escape. Each
request is checked again. The authorization log records the method, host and
reason. No reusable permission is created.

The default [list of documentation hosts](../src/sandbox/mod.rs) includes
`doc.rust-lang.org`, `docs.rs`, `docs.python.org`, `developer.mozilla.org`,
`go.dev` and `docs.npmjs.com`. Names must match exactly. You can replace
the list in your [global configuration](configuration.md#automatic-https-hosts).
Other hosts, nonstandard ports, sensitive paths and explicit ask rules still
require a decision. A deny rule blocks the request. Automatic exceptions
are unavailable for background, parallel, terminal, delegated or headless
calls, restricted workspaces and backends without enforced network isolation.

With `/sandbox net allow`, scripts and inline code ask every time at
`balanced` and `auto-accept`, because they could reach the network. The approval
card says so when blocking the network, or turning the sandbox on, would be
enough to [run the command unasked](autonomy-and-permissions.md#project-code-in-an-offline-sandbox).

### Servers on this computer

The network block covers `localhost` too, so a process in the sandbox cannot
reach your development server. For `curl` reads such as
`curl -s http://localhost:3000/health | jq .status`, Bonsai makes the request
itself and passes the answer to the rest of the command. The request must come
first, use GET or HEAD, and name `localhost`, `127.0.0.1` or `[::1]`. It ignores
proxies and redirects and reads at most 5 MiB. The block stays in place for
every process.

### Public developer services

With `/sandbox net auto` at `auto-accept` or `yolo`, a single, literal command
can use a public service without a prompt, even on its first call. The same
workspace, foreground and policy checks apply as for the HTTPS reader.
Bonsai chooses a specific operation and rechecks its destination before use.
The command itself gets no reusable permission.

| Example | What Bonsai does | Conditions |
| --- | --- | --- |
| `gh pr view 42 -R org/repo --json number,title,state` or `gh issue view 17` | Read a [pull request](https://cli.github.com/manual/gh_pr_view) or [issue](https://cli.github.com/manual/gh_issue_view) via `api.github.com` | Numeric ID and an explicit repository or conventional HTTPS GitHub origin. A matching public GitHub URL also works. |
| `gh repo view org/repo --json nameWithOwner,defaultBranchRef` | Read [repository metadata](https://cli.github.com/manual/gh_repo_view) via `api.github.com` | Explicit repository or inferred origin. No README or account-specific data. |
| `gh release view v2.0.0 -R org/repo --json tagName,publishedAt` | Read [release details](https://cli.github.com/manual/gh_release_view) via `api.github.com` | A simple tag or the latest published release. No assets are downloaded. |
| `npm view react version license` or `npm show is-number versions --json` | Read [package metadata](https://docs.npmjs.com/cli/v11/commands/npm-view/) from `registry.npmjs.org` | Unscoped public package, no custom registry settings detected. The aliases `info`, `show` and `v` also respect rules for the equivalent `npm view` command. |
| `git ls-remote --heads origin main` or `git ls-remote --symref https://github.com/org/repo.git HEAD` | [List remote references](https://git-scm.com/docs/git-ls-remote) in isolation | A conventional HTTPS origin or an explicit HTTPS URL on GitHub or GitLab. Literal reference names only. No local refs or `FETCH_HEAD` updates. |
| `git fetch`, `git fetch origin main` | Download to private staging, then [fetch from that copy](https://git-scm.com/docs/git-fetch) into the local repository offline | Single conventional HTTPS origin on `github.com` or `gitlab.com`, standard tracking refs, no submodules, extra remotes, hooks configuration, rewrites or helpers in local config. |
| `cargo fetch` or `cargo fetch --locked` | Verify missing archives from `static.crates.io` and finish with [Cargo offline](https://doc.rust-lang.org/cargo/commands/cargo-fetch.html) | Existing lockfile, standard crates.io sparse cache, no alternative sources or custom Cargo configuration. Each missing version and checksum must match the local index. |

The metadata lookups return untrusted API data. Output may differ from
the CLI. GitHub views support selected JSON fields. For example, `author`
returns a login and `labels` returns label names. npm can return several
release fields in one request. Select `versions`, `dist-tags` or
`dist-tags.latest` separately from release fields and without a version suffix.
A response over 5 MiB fails without a partial result.

Specifying a branch instead of a PR number, opening a browser, using
a private registry or adding a command outside the [read pipeline](#read-pipelines) selects the
ordinary permission path. There is no automatic login or retry with a token.
If the service reports an exhausted anonymous quota, Bonsai tells you to
wait for a reset. Even anonymous requests reveal repository and package
names to the service.

Git uses a separate system Git process with a clean environment. Its writable
directory is limited to staging. It uses HTTPS with a [pinned address](https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpcurloptResolve),
no redirects, no hooks and no credential helpers. Only `git fetch` can download
the full history again. Import into the project happens only after that process exits,
with network access blocked. Cargo accepts up to 32 missing archives, 5 MiB
per archive and 32 MiB total. It checks SHA-256 before publishing each file
without replacing existing files. Already verified downloads may remain in
the cache if a later step fails. A cold index needs the ordinary approval path.

### Read pipelines

At `auto-accept` and `yolo` with `/sandbox net auto`, a single eligible
HTTPS read, GitHub view, npm lookup or Git reference listing can feed up to
six offline filters. These examples use the same filter rules across sources.

```sh
curl -s https://doc.rust-lang.org/book/ | grep -i title | head -5
gh pr view 42 -R org/repo --json author | jq -r .author.login
npm view react version license --json | jq -r .license
git ls-remote --heads origin | cut -f 2 | sort -u | head -10
```

Bonsai checks the complete pipeline before connecting, including the
destination, each stage and the original command. A matching deny blocks it.
An explicit ask requires a one-time decision. The pipeline neither uses nor
creates a saved read exception. Each filter receives the previous result on
stdin. It runs in a separate sandbox with networking blocked, no writable
workspace or cache roots, and a clean environment. Bonsai resolves system
executables in `/usr/bin` and `/bin`, ignoring the project's PATH.

The [filter grammar](../src/tool/bash/pipeline.rs) covers simple line
windows, searches, column selection, JSON field paths, sorting, counting
and other stdin-only forms. Each stage is limited to 5 MiB. Filters process
the built-in client's text, which can differ from raw CLI bytes. Output
remains untrusted. A failed approved pipeline stops without shell retry.
Unknown stages, missing utilities, scripts, substitutions, redirects and
additional network operations follow ordinary authorization. Run `git fetch`
and `cargo fetch` separately because they update local state.

## Sandbox escapes

A confined command that legitimately needs to step outside (e.g.
`rustup update`) can request `escape_sandbox: true` on the `bash` tool. This
is a single audited step-past:

- When the command itself also needs permission, one sandbox-warning modal
  approves both the command and its escape; Bonsai never stacks a separate
  command prompt in front of it.
- It normally offers **allow once**, **allow for this session** (remembered for
  that exact working-directory + command pair), or **deny**.
  A combined destructive confirmation offers only **allow once** and **deny**.
  Escapes are never persisted.
- A failed command's text alone never authorizes an escape. For two minutes
  a matching failure can lift the workspace-only shortcut for a single
  retry, which still needs approval. DNS failures only suggest an escape
  when the process actually ran with networking blocked.
- Ordinary command approvals never grant an escape. The two highest levels
  can offer a separate, scoped exception as described below.
- Supported anonymous `curl`, stdout-only `wget` and body-only HTTPie and xh
  reads can use a [resource-specific HTTPS exception](autonomy-and-permissions.md#narrow-approvals) before starting
  a process. This grants no general network access to a child.
- A denial **aborts** the command rather than silently running it confined
  (the model expects the unconfined semantics).
- Escapes are foreground-only: they cannot combine with background,
  interactive, or parallel execution.
- Headless runs deny escape prompts at every autonomy level.

### Reusing a sandbox decision

On `auto-accept` and `yolo`, an unnecessary escape request for a recognized
workspace inspection such as `ls -la` or `rg foo src` runs confined. This
also covers local inspections joined with `&&` and display filters, such as
`pwd && git status --short | sort | head -5`. Each stage must qualify. A genuine
failure can restore the prompt for a retry. Giving the original command extra
access for the first time requires approval, including in `auto`. Builds and
tests can run project code. GitHub and GitLab clients can use credentials.
Check the displayed scope before pressing **Enter**.

- **Network for similar commands** allows the matching child process and its
  children to use the network. The filesystem sandbox stays active. This option
  requires an enforced network block. It covers selected Cargo, Go, Python,
  Node, package-manager and build tasks, and GitHub/GitLab reads with an
  explicit repository and item number. For example, an exception for
  `cargo test -p api login` can cover `cargo test -p api logout` in the same
  directory. A different package or a different task gets a fresh evaluation.
  If filesystem restrictions still block the process, an explicit retry can
  request an exact escape.
- **Escape similar** allows a full escape only for supported Docker inspection
  variants. For example, changing the line count in `docker logs --tail 20 api`
  keeps the same container. Switching to `worker` needs a new decision.
- For both, **A** grants a full escape once and **S** grants a full escape for
  the exact command and directory this session. **D** declines. Other prompts
  keep their existing options. One-time approvals never teach a rule.

Only explicit foreground escape requests can use these grants. They do not
change shared sandbox settings. Changing the sandbox, network policy, autonomy
or conversation invalidates them. Use `/permissions` to revoke one earlier.
Anonymous HTTPS reads have their own narrower resource scope.

## Commands and settings

- `/sandbox` or `/sandbox status` — status modal (backend, posture, writable
  roots).
- `/sandbox on` / `/sandbox off` — toggle confinement.
- `/sandbox net auto` keeps project commands offline and permits selected public downloads.
  `/sandbox net deny` requires confirmation for a network exception. `/sandbox net allow` enables it.
  The old aliases `net on` and `net off` still turn the **block** on and off.
- Add `--temporary` to any toggle to apply it until exit without updating
  the saved preference, for example `/sandbox net allow --temporary`.
- **command sandbox** and **sandbox network** in `/settings` persist these
  preferences (interactive sessions restore them at startup; headless reads
  posture from config/env only).

Environment defaults:

| Variable | Values | Default |
| --- | --- | --- |
| `BONSAI_SANDBOX` | `1/on/true/yes/enabled` vs `0/off/false/no/disabled` | on when a backend is available |
| `BONSAI_SANDBOX_NETWORK` | `deny/denied/block/off` vs `allow/allowed/on` | unset, process networking blocked |
| `BONSAI_SANDBOX_WRITABLE_ROOTS` | colon-separated paths | empty |

Env wins over the `[sandbox]` config section, per the normal
[precedence](configuration.md#layering).

## Interactions with the rest of the system

- **Bash auto-accept requires the sandbox.** The Bash `auto-accept` level
  honors its high-risk ceiling only while Seatbelt or Bubblewrap is active;
  otherwise, also with Landlock, it behaves as `balanced`. See
  [Autonomy and permissions](autonomy-and-permissions.md#autonomy-levels).
- **WebFetch, WebSearch and HTTP hooks** refuse requests and record the
  denial in the authorization ledger when an active sandbox denies network.
  The selected anonymous reads above use their own checks.
- **MCP stdio servers** spawn inside the sandbox wrapper when it is active.
- **`bonsai doctor` proves enforcement**: its sandbox check performs a
  control write inside a writable root (must succeed) and a write outside
  every root (must be blocked), plus a network-denial probe — it verifies the
  backend actually enforces, not just that it exists.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Shared sandbox handle & env defaults | `src/sandbox/mod.rs` |
| Seatbelt profile | `src/sandbox/macos.rs` |
| Bubblewrap wrapper & probes | `src/sandbox/linux.rs` |
| Landlock helper & probe | `src/sandbox/landlock.rs`, break-out tests in `tests/landlock_sandbox.rs` |
| Writable-root policy & escapes | `src/sandbox/policy.rs` |
| Doctor enforcement probe | `src/doctor/` |
