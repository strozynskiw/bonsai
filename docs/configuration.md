# Configuration

bonsai reads a layered `.bonsai/config.toml` — edit the file and relaunch
(or `/config validate` to check it in place first). Config is the substrate
the extensibility surfaces build on: [MCP servers](mcp.md), [hooks](hooks.md),
the [sandbox](sandbox.md) posture, and [verification](#verification)
commands. You can also just ask bonsai — the built-in `customize` and
`provider-setup` [skills](skills.md) teach the agent every extension surface,
with CI-checked examples.

## Layering

Two files, merged with everything else in a fixed precedence:

```
CLI > env > .env > project > global > defaults
```

- **project** — `<project>/.bonsai/config.toml`, git-trackable. Active only
  in a [trusted workspace](security.md#workspace-trust).
  `BONSAI_CONFIG=<path>` redirects which file is read for this layer (the
  override itself comes from the environment, so it works even in an
  untrusted workspace).
- **global** — `$BONSAI_HOME/config.toml` (default `~/.bonsai/config.toml`).
- At startup a previously trusted folder can supply its own regular `.env`
  file. Parent folders and symlinks are skipped. Existing environment
  variables take precedence. Set `BONSAI_DOTENV=0` to skip this step.
  To use project variables on first launch, grant trust first with
  `bonsai trust` in that folder.
- There is no `--config` CLI flag yet; the env override covers that need.

Merge rules per section:

| Section | Rule |
| --- | --- |
| `[mcp.servers.<name>]` | keyed by name, **whole-entry replace** — a project entry replaces a same-named global one wholesale |
| `[[hooks]]` | concatenated global-first then project, in fire order; a same-**named** project hook shadows the global one (so `enabled = false` in the project disables a global hook) |
| `[sandbox]` | `writable_roots` union, `deny_network` scalar with higher layer winning, `auto_https_hosts` global only |
| `[permissions]` | global only |
| `[questions]` | global only |
| `[verification]` | `test`/`build` whole-list, higher layer wins; same for `after_edit` |
| `[worktree]` | `setup` whole-list and `first_port`, higher layer wins; `env` and `exclusive` merge by name |

## Fault tolerance

Loading is per-entry resilient: one malformed `[mcp.servers.x]` or `[[hooks]]`
table degrades to a diagnostic naming the entry and field, and the rest of
the file still applies. Only a file that fails TOML parsing entirely drops
the whole layer. Unknown top-level keys are ignored with a
forward-compatibility note; `skills`, `commands`, and `providers` are
reserved for future releases. `schema_version = 1` guards forward
compatibility — a file written by a newer bonsai loads best-effort with a
warning. See the [compatibility contract](compatibility.md).

## The schema

Every top-level section is optional; a file states only what it overrides.

```toml
schema_version = 1

[sandbox]
deny_network = true       # require approval for exceptions, false opens process networking
writable_roots = []       # extra paths, unioned with BONSAI_SANDBOX_WRITABLE_ROOTS

[verification]
# Omit a lane to detect it from project manifests; an empty list disables it.
test = ["cargo test --locked"]
build = ["cargo build --release --locked"]
after_edit = "quick"      # off | quick (default) | ask | on; see below

[worktree]                # for subagents that write in parallel; see below
setup = ["npm ci"]        # run in each new worktree before its subagent starts
first_port = 41000        # each worktree gets ten ports, counted from here

[worktree.env]            # set for every command in that worktree
DATABASE_URL = "postgres://localhost/app_{slot}"
COMPOSE_PROJECT_NAME = "app{slot}"
PORT = "{port}"
CARGO_TARGET_DIR = "{build}"

[worktree.exclusive]      # commands that must not run at the same time
simulator = ["npm run test:ios*"]

[update]                  # native self-update; see getting-started.md
mode = "auto"             # auto (default) | notify | off
# pin = "0.2.0"           # hold a deliberate downgrade: newer releases are
                          # surfaced but never auto-installed

[keys]                    # terminal shortcuts, global file only; see below
find = "ctrl+r"
prompt_history = "alt+r"

[composer]                # message box, global file only
vim_mode = false          # see tui.md#vim-mode

[permissions]             # global file only
# reviewer = "openai:gpt-5-mini"  # a model that looks at approval requests first;
                          # off when unset, see autonomy-and-permissions.md

[questions]               # global file only
# timeout_seconds = 300   # assume the recommended option after this time;
                          # when unset, questions wait for you

[mcp.servers.<name>]      # see docs/mcp.md for the full field reference
transport = "stdio"       # or "http"
command = "npx"           # stdio: command/args/env/cwd
# url = "https://…"       # http: url/headers/oauth_client_id/oauth_scopes
enabled = true
allow_tools = []          # empty = every discovered tool
capabilities = []         # read/write/network/shell/irreversible/untrusted_output
batching = "serialized"   # or "path_scoped"
timeout_secs = 30

[[hooks]]                 # see docs/hooks.md for the full field reference
name = "cargo-fmt"
event = "PostFileWrite"   # SessionStart/SessionEnd/UserPromptSubmit/Stop/Pre|PostToolUse/Pre|PostFileWrite/Pre|PostBash
matcher = { path = "**/*.rs" }          # and/or { tool = "<glob>" }
action = { type = "shell", command = "cargo fmt -- \"$BONSAI_FILE_PATH\"" }
timeout_secs = 30
blocking = false
on_failure = "warn"       # or "block" (fail-closed, blocking hooks that can veto)
enabled = true
```

### Keyboard shortcuts

In the **global** `~/.bonsai/config.toml`, `[keys]` changes the shortcuts of
the terminal app. Name an action and give it one shortcut or a list. The
default then stops working for that action. Restart bonsai to apply a change.

```toml
[keys]
find = "ctrl+r"
prompt_history = "alt+r"
cursor_left = ["alt+b", "f11"]
```

Write a shortcut as `ctrl+x`, `alt+x`, `alt+enter`, `shift+tab` or `f1` to
`f24`. `/keys` and the hints on screen show the shortcuts in use.

- `/config validate` reports unknown actions, shortcuts that cannot be used and
  two actions on one shortcut. Such an entry keeps its default.
- `Ctrl+C` stops work. To exit, press it twice more within three seconds.
  When idle, the two exit presses are enough.
- `Enter`, `Esc`, `Tab`, `Backspace` and the arrow keys keep their meaning.
- Approval prompts and other dialogs keep their own keys.
- A project's `[keys]` section is ignored.

| Action | Default | Does |
| --- | --- | --- |
| `quit` | `Ctrl+Q` | quit |
| `find` | `F7` | find text in this session |
| `work` | `F9` | open the session's tasks, edits and results |
| `next_step` | `F8` | draft the next task |
| `tasks` | `Alt+T` | background tasks |
| `subagents` | `Alt+S` | subagent tasks |
| `approval_level` | `Alt+M` | next approval level |
| `switch_agent` | `Shift+Tab` | next agent |
| `implement_plan` | `Alt+I` | implement the plan |
| `cycle_focus` | `Ctrl+T` | next pane |
| `latest_message` | `Ctrl+End` | jump to the latest message |
| `copy_mode` | `Ctrl+G` | let the terminal select text |
| `select_all` | `Ctrl+A` | select everything in the composer or chat |
| `newline` | `Alt+Enter`, `Shift+Enter` | new line |
| `previous_prompt` | `Ctrl+P`, `Alt+Up` | previous prompt |
| `next_prompt` | `Ctrl+N`, `Alt+Down` | next prompt |
| `prompt_history` | `Ctrl+R` | search recent project prompts |
| `paste` | `Ctrl+V` | paste text or an image |
| `preview_paste` | `F2` | preview pasted text and attachments |
| `restore_message` | `F3` | restore the last message that was not delivered |
| `edit_rejected` | `F4` | edit a rejected prompt |
| `choose_model` | `F5` | choose another model after a rejected prompt |
| `edit_draft` | `F6` | open the draft in an external editor |
| `undo` | `Ctrl+Z` | undo |
| `redo` | `Ctrl+Y` | redo |
| `cursor_left` | `Ctrl+B` | move left |
| `cursor_right` | `Ctrl+F` | move right |
| `line_end` | `Ctrl+E` | end of the line |
| `delete_char` | `Ctrl+D` | delete the next character |
| `delete_word` | `Ctrl+W` | delete the previous word |
| `delete_to_start` | `Ctrl+U` | delete to the start of the line |
| `delete_to_end` | `Ctrl+K` | delete to the end of the line |

In the composer, **F6** opens a private copy of the draft in `$VISUAL` or,
if unset or blank, `$EDITOR`. Set it in your shell before starting Bonsai.
Use an executable name or absolute path outside the project. Quote paths
with spaces. Arguments such as `code --wait` work without a shell.
Save and close the editor to return to the composer. Nothing sends until
you submit. If you have attachments, leave their numbered markers intact
and in order. Only the markers go into the file. Bonsai removes its
temporary folder when the editor exits and keeps the original draft if
the editor fails.

### Automatic HTTPS hosts

In the **global** `~/.bonsai/config.toml`, you can replace the built-in list
of documentation hosts and restrict [public developer services](sandbox.md#public-developer-services).
Choose only sites you trust to see the requested URL. A site receives the
path even on an anonymous request. A replacement list limits both features at
`auto-accept` and `yolo`. Include the exact service hosts you want to keep.
By default service hosts are reserved for the corresponding operations.
Explicitly listing a service host also enables eligible direct HTTPS reads
there. The example below disables automatic Git, GitHub, Cargo and npm downloads.

```toml
[sandbox]
auto_https_hosts = ["docs.rs", "docs.python.org"]
```

Use exact hostnames without schemes, ports or wildcards. An empty array
disables automatic reads. The project configuration cannot add destinations.
Omit `deny_network` and leave `BONSAI_SANDBOX_NETWORK` unset to restore your
saved network mode at startup. A saved block remains `deny` until you choose
`/sandbox net auto`.

### Questions

A question from the agent waits for your answer while other work goes on. To
let the recommended option stand in for you after a while, set a limit between
10 and 3600 seconds in the **global** `~/.bonsai/config.toml`:

```toml
[questions]
timeout_seconds = 300
```

A shorter limit from the model does not count. [Goals](slash-commands.md#persistent-goals)
have their own limit. No limit ever answers a permission prompt.

### Verification

`/test` and `/build` run the configured (or manifest-detected) command
profiles through the agent's normal bash permission, sandbox, hook,
cancellation, and transcript-evidence path. Cargo, Node package scripts, Go
modules, and Python projects are detected from their manifests in stable
order; a `Cargo.lock` adds `--locked`.

`after_edit` decides what happens when the agent has changed files and is
about to answer:

| Value | Effect |
| --- | --- |
| `quick` (default) | Bonsai runs the tests itself, or the build when there are none. |
| `on` | The agent works through the whole profile, however long it takes. |
| `ask` | The same after you agree; skipped where nobody can answer. |
| `off` | Nothing runs. |

`quick` never asks and never waits long. It leaves the checks out when:

- the agent already ran a test on the final files, whatever the result;
- a command would need your approval, or a rule denies it;
- the checks took 60 seconds or more before. Bonsai then tries only the
  tests of the changed packages. Checks it has not timed yet are stopped after
  60 seconds;
- you wrote something like "do not run the tests".

A pass costs no extra model turn. After a failure the agent sees the output,
fixes what its change broke within the usual two attempts, and reports what
still fails. The task itself still counts as completed, since the check may have
failed before too. The completion report says which checks passed and why others
did not run.

In headless mode, `bonsai -p /test` or
`-p /build` expands to the same bounded workflow, and stale, failed,
interrupted, or incomplete verification exits non-zero.

For Node projects, Bonsai detects `test` and `build` independently in the
`scripts` section of `package.json`. Each script needs a nonblank string.
An empty placeholder can make npm exit successfully without running a check.

Blank entries in a test or build list are ignored. Bonsai keeps significant
spaces when selecting a configured command, including a final escaped
space. For readability, quote arguments such as `'invoice '` in the
command so the last space is visible. This applies to the combined
project checks in `/batch` and to `bonsai recheck` as well.

Test output checks also recognize runner names ending in `.exe` regardless
of case. For example, `Python.exe -m unittest` reporting zero tests leaves
verification incomplete, just like `python -m unittest`. The Windows Python
launcher also works for unittest and pytest result checks, including
`py -3 -m unittest` and `py.exe -3.12 -m pytest`. For package scripts such
as `npm.cmd test` and `bun run test`, a Node summary with no tests run also
leaves verification incomplete. Bonsai on Windows is a
[preview](getting-started.md#windows-preview).

For a Make project, ask the agent to run `make test` from the project root.
Bonsai can use that exact command as test evidence when it runs on the
delivered files and exits successfully. A Makefile alone selects no test
command. To run it with `/test`, set `test = ["make test"]` under
`[verification]`.

Have the recipe print a result. Silent runs, common up-to-date or ignored
error messages, and nonempty `MAKEFLAGS`, `GNUMAKEFLAGS` or `MFLAGS` in
the environment or worktree settings leave the result unconfirmed. This
includes flags such as `-j`. As with any project script, the recipe is
responsible for running the tests and propagating failures.

Use commands that execute the tests. Runner help, version output and test
listings such as `pytest --collect-only` and `cargo test -- --list` leave
a configured test incomplete even when the command exits successfully.

For Python `unittest`, pytest and `node --test`, a zero exit code alone
doesn’t confirm that tests ran. Keep the runner’s summary visible. A suite
with no tests or only skipped tests leaves verification incomplete. Node’s
TAP and spec counters also apply when visible through a package script
such as `npm test`. When a Node test filter is visible, keep the names of
passing tests in the output. Node can report a file as passing even when
the filter selected no tests. A filename alone leaves the result
unconfirmed. Other package scripts may use a different runner and still
rely on its exit status.

If you search for leftover references after testing, separate the output
with a literal marker. For example, in
`python3 -m unittest 2>&1 | tail -5; echo "--- leftovers"; grep -rn old src || true`,
Bonsai reads the test summary before the marker. The `|| true`
fallback applies only to the search. Putting it on the test itself cannot
confirm a pass.

For `go test`, keep the package results visible. A cached pass counts.
Packages with no test files can accompany a passing package. If no
package ran tests, a listing or a compile-only run cannot confirm a fix.
Go's plain output can hide skipped tests. Use `go test -json ./...` for
a stricter check that requires a named test to pass. Run benchmarks
separately. Listing, benchmark and custom executor flags can produce
an ordinary package pass without running tests. A worktree-specific
`GOFLAGS` override also leaves Go checks unconfirmed.

Bonsai can record one Ruby Minitest or Perl test file after you approve
the command. For example, run `ruby -Ilib test/test_pages.rb` or
`prove -l t/export.t`. Keep the runner’s summary visible. Minitest needs
a run that wasn’t skipped and at least one assertion. For Perl, check that
`prove` names the file, reports tests and prints `Result: PASS`. Its
default summary can hide skipped assertions. A file check covers that
command alone. Set `[verification]` to choose the suite for `/test`.

For a small, flat Python `tests/` directory, Bonsai can recognize
`unittest.TestCase` modules and select `python3 -B -m unittest discover -s tests -v`.
On Windows it uses `python` instead of `python3`. The `-B` flag prevents
Python from writing bytecode that would show up as new files during
verification. Detection reads project files without importing modules or
invoking Python. Pytest settings, mixed suites and layouts too large or
ambiguous to classify keep the existing `python -m pytest` fallback.
Set `[verification].test` explicitly to choose a different
interpreter, runner or test directory. An empty list disables test
discovery. Bonsai does not install a test runner.

Bonsai keeps your selected reasoning effort when running checks and reporting
a pass. If a repair fails, a model that supports higher effort can still use
it for the next repair. A passing check clears that temporary increase.

In a Cargo workspace, the agent learns after its first edit which packages are
affected, and tests only those while it works. The run after an edit starts with
the tests of these affected packages: those with changed files and all that use
them. They fail sooner than the whole suite. Your project's own checks follow
and decide the result. The first step is left out when a change may reach every package (the
top `Cargo.toml`, `Cargo.lock`, `.cargo/`, a file outside all packages that is
not documentation), when your test command is not a plain `cargo test`, and when
your checks usually take less than 20 seconds anyway.

A check that the agent already passed on the final files is not run again. Bonsai
recognizes it as a part of a longer command, with its output piped through a
filter such as `tail`, and as a `cargo test` with its flags in another order or
with a `--workspace` that changes nothing. It must have run in the project's
folder. Anything that may select other tests or another build, such as
`--release` or `-p`, counts as another check.

Bonsai learns from the last 20 runs of each check in the project:

- **How long it takes.** After three passing runs, however the agent wrote the
  command, it knows the usual time and gives the command enough of it, so slow
  checks are not cut off. While the agent still works, a check that usually takes
  30 seconds or more runs in the background.
- **Whether it fails without a reason.** When a check failed and then passed on
  the same files at least twice, its next failure is repeated once before the
  agent looks for a cause. A pass then is still reported as unstable, not as
  passed. A second failure is repaired as usual.

This never changes which checks run or when one counts as passed.

### Verification evidence and freshness

Bonsai captures a canonical workspace binding immediately before each
recognized verification Bash command executes. The deterministic BLAKE3
identity includes canonical repository/worktree roots, Git `HEAD`, index and
tracked-worktree state, relevant non-ignored untracked source/config inputs,
the command working directory, normalized command and verification
configuration, selected environment inputs (including `PATH`), and the
resolved executable's content fingerprint. Capture never launches the
candidate command or a `--version` probe. In a non-Git project the same model
uses a content fingerprint of relevant project inputs. Ignored build products
stay outside the input set. Untracked inputs include source, tests, fixtures,
snapshots, build and package manifests, and paths the command names. A check
also includes non-ignored `.txt` files outside documentation directories.
A test can read a new `cli.txt` even when its command never mentions the file.
Writing plain notes alone does not require a project check.

An older saved pass cannot distinguish a missing text file from one the
old input rules skipped. The first upgrade to these rules therefore marks
previous passes out of date, even in unchanged projects. Run the checks
again to establish a result for the current files. Saved reports remain
available as history.

Tracked and staged changes participate unless they are documentation prose
(`docs/`, `*.md`, `README`, and similar files). An explicit input or a known
build file such as `requirements.txt` still counts inside `docs/`. Any
change the capture cannot classify — an unscoped mutation attributed to the
active agent task, a non-UTF-8 path, or a diff too large to path-scope — remains
conservatively invalidating.

Automatic snapshots record a project link without reading file contents
outside the project. A relevant input that points outside the project or
cannot be checked blocks verification evidence, even if the command exits
successfully. A link to an ordinary file inside the project includes that
file's content. Installed tools on the system search path remain separate.
For nested Cargo checks, the binding includes intermediate Cargo config
files inside the project. If the artifact directory cannot be established
within this scope, Bonsai runs the command without sharing a result.
Shell commands still use the normal permissions and sandbox.

Manual recognized Bash checks (including auto-backgrounded checks) and
`/test`/`/build` workflows use the same evidence path. A logical check persists
its binding, exit state, tool-call id, attempt count and timestamps,
failure-signature history, and typed terminal reason. Identical retries
aggregate into that record. If unchanged inputs
already produced the same deterministic failure, Bonsai records a
`repeated_deterministic_failure` blocked request instead of launching Bash
again. A failure is confirmed deterministic only after two executions produce
the same normalized failure signature against the same binding; changing the
workspace, command, working directory, configuration, environment, or
toolchain permits another execution.

At the true TUI/headless completion boundary Bonsai captures a delivery
binding for every check. A pass is **fresh** only when every execution binding
is valid and equals its corresponding delivery binding. Equal `HEAD` alone is
not sufficient: dirty tracked files, staged changes, relevant untracked
inputs, dependency/config changes, and toolchain/environment changes all
participate. Completion evidence is structured as `fresh`, `stale`, `skipped`,
or `blocked` and includes a short binding id. When a turn mutated nothing a
check can observe, verification is not required for that turn and the post-edit
gate stays unarmed. Skips and capture failures use
typed reasons such as `policy_disabled`, `user_skipped`, `cancelled`,
`time_limit`, `approval_needed`, `environment_blocked`, and `interrupted`;
freshness is never inferred from
the assistant's final prose.

These records describe evidence; they do not independently define the final
task-success policy. Cross-session execution sharing is also outside this
mechanism.

### Worktrees of subagents

Subagents that [write in parallel](agents.md#tasks-that-write) each work in a
worktree of their own. `[worktree]` gives those worktrees what they can't share.
Bonsai sets the names and ports; creating the database or starting the services
is up to your `setup` commands or your tests.

`setup` runs in order before a subagent with shell access starts, through the
same permissions, sandbox and hooks as its other commands. If a command fails,
that task doesn't start. Files the setup changes are not part of the task's
result.

Values in `[worktree.env]` can use:

| Placeholder | Value |
| --- | --- |
| `{slot}` | a number no other open worktree has, starting at 1 |
| `{port}`, `{port+1}` … `{port+9}` | ten ports of its own |
| `{build}` | a writable folder outside the worktree, removed with it |
| `{root}` | the project's folder in the worktree |

Variables that decide how programs are found or run, such as `PATH`, `HOME`,
`LD_*`, `GIT_*` and `BONSAI_*`, can't be set here. A mistake in this section
stops parallel writing tasks from starting and is listed by `/config`.

`[worktree.exclusive]` names something only one command may use at a time, with
patterns like those of [permission rules](autonomy-and-permissions.md#permission-rules). A matching command
waits until the resource is free, in every session and worktree of the project,
yours included. Waiting doesn't count towards the command's time limit.

## `/config` commands

- **`/config`** — the merged view: layer paths and provenance, every MCP
  server and hook annotated with the layer that won
  (`global`/`project`/`env`) and its file, the sandbox, approval reviewer and
  verification summary, plus any load diagnostics.
- **`/config validate`** — re-parses both layers from disk without
  restarting and prints diagnostics, so you can fix a typo and re-check
  without relaunching. (Configuration changes still take effect on
  relaunch.)
- **`/config edit [project|global]`** — prints the file path(s) to open.

## Resource directories

Beyond `config.toml`, bonsai discovers file-based resources from
conventional directories, highest precedence first:

1. `<project>/.bonsai/<kind>/`
2. `<project>/.claude/<kind>/` (cross-tool compatibility)
3. `<project>/.agents/<kind>/` (cross-tool compatibility)
4. `$BONSAI_HOME/<kind>/` (global)

where `<kind>` is `agents/` (flat `<name>.md` — [custom agents](agents.md)),
`skills/` (`<name>/SKILL.md` — [skills](skills.md)), `commands/` (flat
`<name>.md` — [custom slash commands](slash-commands.md#custom-commands)),
`themes/` (flat
`<name>.toml` — [theming](theming.md)), and `memory/`
([memory](memory.md), `.bonsai` + `$BONSAI_HOME` only). A project resource
shadows a global (and built-in) one of the same name; within a project,
`.bonsai` > `.claude` > `.agents`. A `.disabled` file (one name per line) in
any resource directory suppresses entries — skills, themes, and custom
commands alike. A suppressed entry is not loaded again on the next launch,
and `/skills` keeps listing suppressed *skills* so they can be turned back
on. (A custom subagent is parked by its own `enabled: false` instead.)
[MCP servers](mcp.md#turning-a-server-off-for-good) use the same format at
`.bonsai/mcp.disabled` / `$BONSAI_HOME/mcp.disabled`. Project resources
require workspace trust.

Provider and model catalog overrides live in `$BONSAI_HOME/providers|models`
and `.bonsai/providers|models` — see [Providers](providers.md) and
[Models](models.md).

## Environment variables

For a fresh profile, run `BONSAI_HOME="$(mktemp -d)" bonsai`. On first
start, a separate profile imports legacy settings only from its own
`sessions.toml` or `config.toml`. The default `~/.bonsai` profile also
checks the older platform configuration directory. Provider environment
variables and the project's `.env` can still apply to either profile.

The complete environment surface, grouped. Per-provider credential/model/URL
variables are listed in [Providers](providers.md#built-in-connections).

| Variable | Purpose |
| --- | --- |
| `BONSAI_HOME` | Home directory (default `~/.bonsai`) |
| `BONSAI_CONFIG` | Replace the project config path |
| `BONSAI_DOTENV` | `0/false/off/no` skips the trusted workspace’s `.env` |
| `BONSAI_PROVIDER` | Provider for a new headless run |
| `BONSAI_AUTONOMY` | Startup autonomy level |
| `BONSAI_SELF_REVIEW` | `auto\|on\|ask\|off` startup self-review mode |
| `BONSAI_MODE` | `full\|smol\|tiny\|pure` sets the [work mode](context.md#work-modes) for this process |
| `BONSAI_SMOL` | `on\|off`, the older form of `BONSAI_MODE`, which wins when both are set |
| `BONSAI_EPISODES` | `0/false/off/no/disabled` disables task episodes |
| `BONSAI_SANDBOX`, `BONSAI_SANDBOX_NETWORK`, `BONSAI_SANDBOX_WRITABLE_ROOTS` | [Sandbox](sandbox.md) posture |
| `BONSAI_MAX_GENERATION_SECONDS`, `BONSAI_MAX_STREAMED_CHARS` | Per-attempt generation caps |
| `BONSAI_TIMING_POLICY` | `active_compute` (default) or `wall_clock` — which [clock](timing.md) session time budgets consume |
| `BRAVE_SEARCH_API_KEY`/`BRAVE_API_KEY`, `TAVILY_API_KEY`, `BONSAI_SEARXNG_URL`, `BONSAI_WEB_SEARCH_PROVIDER` | [Web search](language-intelligence.md#web-research) |
| `BONSAI_RUST_ANALYZER`, `BONSAI_TYPESCRIPT_LANGUAGE_SERVER`, `BONSAI_PYRIGHT_LANGSERVER`, `BONSAI_GOPLS` | [Language-server](language-intelligence.md) command overrides |
| `BONSAI_MEMORY_EMBEDDINGS` | `off` keeps [memory](memory.md) retrieval BM25-only |
| `BONSAI_MODELS_DEV_URL` / `_PATH` / `_TTL_SECS`, `BONSAI_DISABLE_MODELS_FETCH` | [Model catalog](models.md#modelsdev) source |
| `BONSAI_CODEX_CLIENT_VERSION`, `BONSAI_CODEX_REASONING_PERSIST` | Codex transport tuning |
| `BONSAI_COLOR_MODE`, `NO_COLOR` | [Terminal color](theming.md#terminal-color-modes) |
| `BONSAI_NOTIFY` | `bell` (default), `desktop`, or `off` — [run-end and approval notifications](tui.md#notifications) |
| `BONSAI_LOG` / `RUST_LOG` | `BONSAI_LOG` takes precedence. Use `info` for startup timings, `bonsai=debug` for detail or `off` to silence tracing. The default terminal level is error and session logs use info. |
| `BONSAI_TRANSCRIPT_LOG` | Write every request/response to disk (debugging; large) |
| `BONSAI_SYMBOL_RESPECT_GITIGNORE`, `BONSAI_REPO_MAP_RESPECT_GITIGNORE` | Symbol/repo-map gitignore handling |

## `/settings`

`/settings` covers the main runtime preferences without file editing: model
(model, work mode, where keys are stored), safety (autonomy, self-review,
command sandbox, sandbox network), appearance (serenity, theme), chats (vim
mode, deleting old chats, support log), per-run budgets (max turns, run time, generation, output,
tool time, parallel agents), session budgets (tokens, turns, output, compute,
cost), and session alerts (tokens, turns, time, cost). Hard budgets
are off by default; session alerts ship conservative soft defaults you can
raise or disable per row, and command-line limits still override saved values
for that run.

In `/settings` and `/mode`, self-review `auto` means **currently off** at
every autonomy level. The [network setting](sandbox.md#network-policy)
shows what commands and web tools can reach on this machine.

Budget time rows are labelled by the clock they charge: `session compute` is
the default policy's active-compute clock, not wall time. See
[Runtime timing](timing.md) for what each clock contains, and for the
`BONSAI_TIMING_POLICY` opt-in to a wall-clock deadline.

Preferences persist in the local database, not in `config.toml`.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Load, layering, diagnostics | `src/config/mod.rs` |
| Schema types | `src/config/schema.rs` |
| Merge rules | `src/config/merge.rs` |
| Validation | `src/config/validate.rs` |
| `/config` command | `src/commands/config_cmd.rs` |
| Resource discovery | `src/resource/discovery.rs` |
