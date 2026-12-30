# Autonomy and permissions

bonsai separates *what the agent may do without asking* (autonomy + permission
rules, this page) from *what a spawned command can physically do*
([sandbox](sandbox.md)) and *which persona and tools are active*
([agents and modes](agents.md)). This page covers command risk
classification, the autonomy ladder, and the permission-rule system.

## Command risk classification

Every shell command is classified into an ordered risk tier before it runs.
Classification is deliberately concentrated in one auditable file
(`src/tool/risk.rs`, with the checks on arguments in
`src/tool/risk/arguments.rs` and the check of where files really are in
`src/tool/bash/reach.rs`):

| Tier | Meaning | Examples |
| --- | --- | --- |
| `read-only` | Reversible, no side effects beyond reading | `ls -la`, `git status`, `git diff`, `git branch` (listing), `gh --version` |
| `low` | Reversible, in-project, low blast radius | `cargo test`, `npm run build`, `git add <paths>`, `git stash`, branch/tag creation, `git merge --abort` |
| `medium` | Mutating but recoverable | `cargo build --release`, `make`, `git commit`, `git fetch`/`pull`/`merge`/`rebase`, `docker` |
| `high` | Hard to undo or wide blast radius | `rm file.txt`, `git push`, `git stash drop`, `npm install`, `npm run deploy`, `docker push`, `docker run -v ../data:/data …`, `curl https://…`, `gh pr create` |
| `destructive` | Always-ask floor; catastrophic or irreversible | `rm -rf build/`, `git push --force`, `git reset --hard`, `git checkout <path>` (discards edits), `docker volume rm`, `docker run --privileged`, `docker run -v /:/host …`, `curl … \| sh` |

How classification works:

- Commands are tokenized (quotes, escapes, control operators) and split into
  segments across `|`, `&&`, `;`, etc. Command substitutions
  (`$(…)`, backticks, `<(…)`) are classified **recursively** (depth ≤8;
  anything deeper is destructive). The final tier is the **max across all
  segments** — a dangerous segment can't hide behind a safe leading command.
- **Every line counts.** Unquoted line breaks separate commands. Comments and
  here-document text run nothing, except substitutions in an unquoted
  here-document. `( … )` and `{ …; }` groups take the tier of the commands
  inside them. `if`, `for`, `while` and `[ … ]` take the tier of the
  commands inside them.
- **Quoted text and values run nothing.** A quoted `|` or `;` is an argument.
- **Variables are filled in.** Setting an ordinary variable is read-only. Each
  command that uses one is judged as written and again with the value in place,
  and the higher tier counts. `f=src/a.rs; cat $f` is read-only, while
  `f=.env; cat $f` and `f=-delete; find . $f` are high. In
  `n=$(command)` the command inside is judged too. Permission rules also see
  the filled-in form, so a deny rule for `cat secrets*` still matches. A
  program named by a variable, a value cut with `${x%…}` and a variable with
  many possible values are destructive.
- **Evaluated values always ask.** Bash runs the command in a value such as
  `a[$(command)]` wherever it evaluates that value, and the value may come from
  a file. So `$((x))`, `${a[x]}`, `${text:x}`, `${!x}`, `[[ $x -eq 0 ]]` and
  `test -v "$x"` are destructive. `$((60 * 60))`, `${text:0:7}` and
  `[ "$x" -eq 0 ]` evaluate nothing but numbers.
- **Guarded variables always ask** when an assignment, `read`, `for` or
  `printf -v` sets them: those that choose a program, such as `PATH` and
  `GIT_PAGER`, those that point a tool at other settings, such as
  `CARGO_HOME`, and those Bash evaluates as they are set, such as `RANDOM`. So
  does `[ $x ]` without quotes, because the value can bring its own `-v name`.
- **Hidden options ask.** For programs with an option that starts another
  program or writes a file, such as `git`, `find`, `rg` and `sort`, an argument
  the shell puts together may be that option: `git grep $x`, `git grep -$(…)`,
  `{-O./tool,-e}`. It is destructive when the text comes from a file, a command
  or a variable the request sets, and high when it comes from file names (`*`)
  or `xargs`. After `--` nothing is an option. Commands that print a commit, a
  date or a number, such as `git merge-base`, are trusted; branch and tag
  names are not, because a cloned repository chooses them.
- **Listing forms are read-only**, even when the program can also change
  things: `tar -tf`, `unzip -l`, `pip list`, `git show-ref`,
  `git branch --list`, `git config <name>`. Only exact forms count. An unknown
  option, or an argument the shell puts together, keeps the usual tier.
- **Fail closed.** A command that can't be tokenized (unbalanced quotes), an
  unknown executable, a project-local script, or a program obscured behind
  `${…}`/backticks classifies as `destructive`.
- **Wrappers are seen through**: `env`, `nice`, `timeout`, `xargs`,
  `nohup`, … classify as the wrapped program, so `timeout 5 rm -rf /` is
  still destructive. So does `rtk` in front of a program it knows, or
  `rtk proxy`, unless the `rtk` on your `PATH` is a file in the project.
  `sudo`/`doas` anywhere is destructive.
- **Interpreters are unbounded code**: `sh -c`, `python`, `node`, `perl`,
  `awk`, `eval`, `source`, `busybox`, … → destructive (version-only
  invocations excepted). From `balanced`, an
  [offline sandbox](#project-code-in-an-offline-sandbox) takes the place of the
  question.
- **Pipe-into-shell** is detected by the downstream *program token*, not a
  substring — `… | sh` is destructive, `… | sha256sum` is not, and the
  spaceless `curl x|sh` is still caught.
- **The temp folder is for scratch files.** Reading below `/tmp` or the macOS
  temp folder is like reading in the project, and writing there is medium.
  Paths with `..`, names that start with a dot, credential files and links that
  lead elsewhere keep asking. So does removing files.
- **Scratch folders are a place to work in an offline sandbox.** From
  `balanced`, commands and scripts then also run in a named folder below the
  temp folder, as in `cd /tmp/try && sh run.sh`, but not in `/tmp` itself.
  Without the offline sandbox they ask.
- **New temp folders are followed.** With the same sandbox, after
  `tmp=$(mktemp -d)` a request can use `"$tmp"` and remove it again with
  `rm -rf "$tmp"`, also in a `trap`. Nothing older than the request can be in
  that folder. Bonsai still asks when the variable could hold anything else,
  when files were moved into the folder, and when the removal names more than
  this one folder. Removing a folder by its written-out path always asks at
  `balanced`.
- **Servers on this computer can be read.** `curl` with GET or HEAD to
  `localhost`, `127.0.0.1` or `[::1]` is read-only. Sending data, following
  redirects (`-L`), saving to a file and any option Bonsai does not know stay
  high.
- **Write redirects escalate, never de-escalate**: a relative target is at
  least medium, any other absolute, `~` or `$HOME` target at least high, and so is a
  credential file such as `.env` or anything in `.git` or `.bonsai`. A raw
  `/dev/*` device is destructive. `rm -rf build > /tmp/log` stays destructive.
- **Paths are followed on disk.** A command is at least high when it writes
  outside the project or to a protected file by way of `../`, a symbolic link
  or an earlier `cd`, and when it does more than read in a folder outside
  (`cd .. && make`, `git -C ../other commit`). So is reading credentials or
  files outside through a link. When a folder is only known at run time, as in
  `cd "$dir" && make`, bonsai asks, except for the new temp folders above. This covers the files a command names;
  a target that is itself a variable (`> "$file"`) and what a program opens by
  itself are left to the [sandbox](sandbox.md).
- **Names that publish ask.** `make`, Gradle and Maven tasks and package scripts
  called `deploy`, `publish`, `release`, `push`, `upload` and the like are high,
  also as part of a name (`deploy:prod`). `build:release`, `test-deploy` and
  `make -n deploy` are not. Nothing can tell what other names do.
- **Arguments count, not only the program.** An option, variable, setting or
  script that starts another program is destructive: `sort --compress-program`,
  `git grep -O`, `git -c core.pager=…`, `GIT_EXTERNAL_DIFF=…`,
  `cargo --config`, the `e` command of `sed`. Harmless values such as
  `GIT_PAGER=cat` keep the command's own tier. Options that write a file
  (`sort -o`, `tree -o`, `uniq in out`, the `w` command of `sed`) are rated
  like a redirect to that file.
- **Sensitive reads escalate**: `cat`/`grep`/`find` targeting `.env`, `.ssh`,
  `.aws`, key material, or absolute/home paths is high. Other readers, such as
  `base64`, `diff`, `sed`, `git show HEAD:.env` and `wc < .env`, are high for
  credential files. The `read`, `read_region`, `read_symbol`, `grep` and `git`
  tools ask about the same files, also through a link. A wider `grep` says that
  such a file matches and leaves its lines out. `.env.example`, `.env.sample`
  and `.env.template` hold no values and don't ask. Bare `env`/`printenv` is high (it dumps secrets) and
  deliberately not allowlisted; so are Git settings that hold a token
  (`git config http.extraheader`) and printing a variable such as
  `$OPENAI_API_KEY`. `${OPENAI_API_KEY:+set}` only tells whether it is set.
- Destructive **shapes** are order- and spelling-independent: `rm` with any
  recursive *and* force flags, force pushes in all spellings
  (`--force`, `--force-with-lease` variants, `+refspec`, bundled `-f`),
  `git reset --hard`, `git clean -f`, branch deletion, fork bombs, `dd`,
  `mkfs*`.
- **Git subcommands use an explicit per-form table** (`git_tier`), not
  prefixes: listing forms of `branch`/`tag`/`remote` are read-only while
  their creation/mutation forms tier as low/medium. `git checkout <name>` is low
  like `git switch`, unless a file has that name: then it could discard edits
  and is destructive. `git checkout -- <path>`, `git restore <path>` and
  unrecognized subcommands stay at the fail-closed default. The tier
  only governs prompting — an active [sandbox](sandbox.md) still confines
  the command (workspace-only writes, network denial) after auto-approval.
- WebFetch to a fresh domain is classified exactly like shell network egress:
  **high**.

## Autonomy levels

The autonomy level sets the ceiling of what auto-runs; everything above the
ceiling prompts. Set it with `/autonomy <level>` (aliases: `default`→ask,
`auto`/`accept`→auto-accept), cycle the confined levels with `Alt+M`, or use
`/yolo` as a shortcut for the top (`/yolo on`→yolo, `/yolo off`→ask,
bare `/yolo` toggles).

| Level | Auto-runs up to | Still prompts | Guardrails |
| --- | --- | --- | --- |
| `ask` | nothing | everything risky | on |
| `conservative` | read-only | low and above | on |
| `balanced` *(default)* | medium | high, destructive | on |
| `auto-accept` | high | destructive | on |
| `yolo` | all risk tiers | sandbox exceptions | explicit denies and OS sandbox |

Three guardrails persist at every level **except yolo**:

- **Project-path confinement** — the bash cwd/workdir is clamped to the
  project root; file tools reject paths outside it.
- **Read-before-write** — `write`/`edit` require the file to have been read
  this session and unchanged since (digest/mtime check).
- **The destructive floor** — destructive-tier actions never auto-run, even
  at `auto-accept`, even when a remembered allow rule matches.

### Project code in an offline sandbox

Unread code sits in the `destructive` tier because nobody can tell what it
does. The sandbox can still bound it. From `balanced` up, Bash runs project
scripts (`./scripts/build.sh`, `bash scripts/x.sh`), language runtimes
(`python3 -c …`, `node build.mjs`, `awk`) and local build tools (`swift test`,
`uv run pytest`, `npx tsc`, `tar`) without asking when all of these hold:

- The command stays in an active sandbox that blocks its network. With
  `/sandbox net allow`, without a backend, with Landlock or for a sandbox
  escape, it asks. The prompt names the setting that would stop the question,
  such as `/sandbox on`.
- No part has a known destructive shape. `rm -rf`, `git reset --hard`, force
  pushes, `sudo`, `sh -c`, `eval` and pipes into a shell always ask. So does
  inline code that names a mass removal such as `shutil.rmtree`.
- The script path is relative and stays below the working directory.
- No saved ask or deny rule matches.

Such code can change or delete files in the workspace, just like `cargo test`,
including edits that no commit holds. `/rewind` cannot bring those back: it
restores only what the file tools changed, and
[no code checkpoint is available](sessions.md#rewind-a-prompt) for a turn that
ran a shell command. Commit first when that matters, use `/fork` to work on a
copy, or choose `conservative` to be asked. `chmod -R` still asks at `balanced`.
Programs Bonsai does not know, such as `osascript` or `launchctl`, still ask.

How the levels interact with other controls

- The `Alt+M` cycle is `ask → conservative → balanced → auto-accept → ask`.
  It **never lands on yolo** — removing the guardrails is always an explicit
  command.
- Bash uses the `auto-accept` high ceiling only when Seatbelt or Bubblewrap
  is active. Without them, or with the weaker
  [Landlock fallback](sandbox.md#landlock-fallback), Bash uses `balanced`. File tools, MCP and WebFetch
  keep the selected level. Check `/autonomy status` for the effective shell
  level and network posture.
- All five levels respect matching deny rules, including the Bash deny floor.
  In particular, switching to `yolo` no longer bypasses a Bash or file deny.
  Use `/permissions` to review and remove user rules.

The status bar shows the level: quiet at `ask`, amber as it rises, red at
`yolo`. Headless runs default to `ask`; raise explicitly with `--autonomy`,
`--yolo`, or `BONSAI_AUTONOMY` (see [Headless mode](headless.md)).

## Permission rules

When an action prompts, you choose:

| Key | Choice | Effect |
| --- | --- | --- |
| `Enter` | Accept the displayed default | once unless the prompt explicitly recommends reusing a scope |
| `A` | Allow once | no rule recorded |
| `S` / `M` | Always for this session | in-memory rule, lost on restart |
| `F` | Allow similar commands in this session | only the variations described in the prompt, in this directory |
| `P` | Always for this project | persisted allow rule, survives restarts |
| `D` / Esc | Deny once | the action fails; no rule recorded |
| `N` | Never for this project | persisted **deny** rule; refused automatically next time, no re-prompt |

For ordinary Bash execution, `S`, `P` and `N` remember the exact command text in its resolved working
directory, including a whole compound command. A different command, quoted
argument, environment assignment, or directory cannot reuse that approval;
it is evaluated normally against the active rules and autonomy level. Explicit
deny and ask rules, and the destructive floor, still apply to a remembered command.
`/permissions` describes these approvals as **exact command in …**, and can
remove them like other rules. Stored descriptions are redacted; matching uses
a fingerprint of the original request. Existing operator-authored glob rules
keep their pattern semantics.

`N` ("Never") is the mirror of `P`: where `P` remembers a "yes", `N` remembers a
"no", so a request you keep rejecting stops asking. It is offered on every prompt
that offers `P` (bash, domain, MCP, hook) but never on the sandbox-escape prompt —
escaping the OS sandbox is the enforcement floor and is never persisted. When a
command needs both ordinary permission and a sandbox escape, one warning modal
covers both decisions. Only one-time approval is available when the command
requires a destructive confirmation. Lift a `Never` rule
the same way as any other: `/permissions remove <id>`.

### Several commands in a row

When the next two to five commands of a turn would each ask, one prompt lists
them all with the reason for each. **A** or Enter allows exactly these commands
once each, **O** asks about them one by one, and **D** or Esc refuses all of
them. There is no session or project choice.

Each command is judged again right before it runs. It asks on its own if its
risk, its target, the rules, the sandbox, the autonomy level or the
conversation changed. A deny rule still wins. If one command fails, the rest
ask again. Unused answers end with the turn.

A command that comes after other work is not asked about early, because the
result of that work can matter. Long commands, sandbox escapes, interactive
commands, web reads and requests for the approval reviewer keep their own
prompts. So do commands whose similar variants Enter would allow.

### After a refusal

A refused command returns a next step to the agent along with the refusal: do
not get the same effect another way, finish the other work, and name the open
step in the final answer. For removals in the offline sandbox it also points to
a temp folder made with `mktemp -d`.

### Similar commands

The autonomy threshold runs first. Commands that already qualify run without
a prompt. When a foreground command still needs permission, the prompt names
the changes that can be reused in this directory and conversation.

| Level | Enter on a recognized command | Enter on a sandbox exception |
| --- | --- | --- |
| `ask`, `conservative` | Once. Use **F** for listed variants | Once |
| `balanced` | Listed variants | Once |
| `auto-accept`, `yolo` | Listed variants if a prompt is needed | The scoped exception when displayed, otherwise once |

When **Enter** offers similar commands, there is no need to press **F**.
In [network auto mode](sandbox.md#first-network-request), selected anonymous
HTTPS reads and [public developer operations](sandbox.md#public-developer-services)
can skip the first prompt at `auto-accept` and `yolo`. The latter include supported
forms of `git fetch`, `git ls-remote`, `cargo fetch`, `npm view` and GitHub
CLI views for pull requests, issues, repositories and releases. Each call is
evaluated independently. Authenticating with a CLI needs a separate decision.
**A** always means once. **S** stays exact for shell commands. For a built-in
HTTPS read, **S** covers the displayed resource. **Enter** uses that same
resource scope from `balanced` when networking is open, or from `auto-accept`
when network access requires an exception. Explicit ask rules and one-time
prompts never suggest reuse. The web UI highlights the recommended button.
`/autonomy status` shows the effective behavior, and `/permissions` lets you
revoke each grant before the conversation ends.

| Approved for similar commands | Also covered | Evaluated separately |
| --- | --- | --- |
| `git log -3 --oneline` | `git log -10 --stat` | `git log other-branch` |
| `git diff --stat` | `git diff --name-only` | `git diff --cached` |
| `rg -n foo src` | `rg -i bar src` | `rg bar tests` |
| `head -10 src/main.rs` | `sed -n '30,50p' src/main.rs` | `cat src/lib.rs` |
| `cargo test -p api login` | `cargo test --package api logout` | `cargo test --workspace` |
| `pytest -q tests` | `pytest -k login tests` | `pytest -p plugin tests` |
| `npm run lint` | `npm run lint --silent` | `npm run build` |
| `docker logs --tail 20 api` | `docker logs --tail 50 api` | `docker logs worker` |
| `gh pr diff 42 -R org/repo` | `gh pr diff 42 -R org/repo --name-only` | `gh pr diff 43 -R org/repo` |

The [tested examples](../src/tool/bash/family/tests.rs) also cover Git
listings, `ls`, `du`, `find`, `fd`, `grep`, `jq`, file previews, Go and Node
tests, Make, Gradle, Maven, pnpm, Yarn, Bun, linters and GitLab. Only known
forms qualify. An existing final `head` or `tail` can change its line count.
Adding a pipe, shell expansion, redirect, environment assignment, unknown
flag or a different working directory requires a fresh evaluation.

For example, `ask` can offer **F** for a file preview, while `conservative`
already allows routine reads. Builds and tests can execute project code and
require an active sandbox for reusable approval. GitHub and GitLab variants
require an explicit repository and item number and use the CLI's normal
credentials. A command approval cannot authorize a [sandbox exception](sandbox.md#sandbox-escapes),
override an explicit ask or deny, or apply to a background job or interactive
terminal.

### Narrow approvals

For a simple foreground request, Bonsai can replace a shell command with
an **anonymous HTTPS read**. At `auto-accept` and `yolo`, the first read
can run automatically on a listed host in [network auto mode](sandbox.md#first-network-request).
This applies to GET and HEAD on port 443 with a literal URL. Bonsai checks
command and domain rules again before connecting. It leaves shell and
sandbox settings untouched. If a prompt is needed it names the built-in client. If normal execution is
already authorized and the network is open, Bash keeps its ordinary path.

- **A** applies once. **S** covers GET and HEAD for the same HTTPS host,
  effective port, exact path and working directory in this conversation.
  The only optional query is `page` with one to six decimal digits. The
  decision includes checking the same origin's `/robots.txt`.
- For example, approving `curl -s 'https://docs.example.org/guide?page=1'`
  with **S** covers `curl -sS 'https://docs.example.org/guide?page=2'` and
  `curl -I https://docs.example.org/guide`. It grants neither WebFetch
  access to the whole host nor permission to run curl outside the sandbox.
- For curl, supported flags are `-s`, `-S`, `-I`, their combinations and long
  spellings. A wget request must explicitly write to stdout, as in
  `wget -qO- https://docs.example.org/guide` or `wget -O - URL`.
  HTTPie (`http`, `https`) and xh (`xh`, `xhs`) accept the body-only form
  `http --body GET https://docs.python.org/3/`. The method may be omitted
  and `-b` also works. These commands can share the same manually approved
  resource after their own rule checks.
  At `auto-accept` and `yolo` with `/sandbox net auto`, a single eligible read
  can feed [offline filters](sandbox.md#read-pipelines). Bonsai checks the
  whole pipeline and each stage, independently of any saved HTTPS grant.
  Headers, cookies, file I/O, uploads, redirects via `-L`, other query keys,
  other pipelines and multiple URLs use ordinary shell rules. A failed or rejected
  built-in read never retries via the shell. The client checks public addresses,
  pins DNS, ignores proxy settings, stops at redirects and returns bounded
  untrusted text. HEAD omits cookies. For exact curl behavior, use the
  ordinary shell form `curl -- https://docs.example.org/guide`. It still
  passes through normal command and sandbox checks.

File decisions cover the **tool, resolved targets and effects** displayed for
the request. The dialog includes a bounded, redacted diff when available.
Changing the target set prompts again if the level requires it. Existing
tool-wide rules remain visible as broad rules. Remove one to replace it with
a narrower approval on the next prompt. Destructive actions below `yolo` and
terminal input requiring confirmation offer only allow-once and deny.

Identical requests and eligible variants recheck saved answers when their
turn arrives. One-time answers are never reused. Switching conversations
clears session rules, including similar commands, HTTP and escape exceptions.
Changing the sandbox posture or autonomy invalidates those exceptions. Deleting the command part of a
combined session grant also revokes its escape. The interactive manager
includes MCP and hook rules. Restart Bonsai to unload an already trusted
hook definition, which may fire repeatedly during its lifetime.

### Rule namespaces

Operator glob patterns and typed approvals have separate matching semantics.
Each tool checks its own namespace.

| Kind | Matches | Prompt |
| --- | --- | --- |
| `bash` | each env-stripped command segment | the standard permission prompt |
| `domain` | a host (WebFetch/WebSearch) | web-domain prompt (records redirect hops) |
| `mcp` | dotted ids like `mcp.github.*` | extension-tool prompt |
| `hook` | `hook.<name>:<hash>` trust records | one-time hook trust prompt |
| `workspace_trust` | the per-project trust record | the trust question |

Evaluation order, first match wins:

1. **Hard-deny floor** — compiled rules no user rule can override:
   `rm -rf /`, `rm -rf ~`, `sudo *`, `chmod 777 *`, `dd *`, `mkfs *`, and
   `curl|wget … | sh` in spaced and spaceless forms. These deny outright, no
   prompt possible.
2. **Session rules** (newest first).
3. **Persisted rules** — project scope first, then global.
4. **Built-in defaults** — allow common read-only commands; explicitly ask on
   `rm *`, `git push/commit/reset/… *`, installs, `cargo build/run *`,
   `make *`, `docker*`.
5. Fallback: ask.

For multi-segment commands, each parsed command's matching rule is evaluated
against that command's risk and the active autonomy level. The resulting
decisions are combined: any deny → deny; else any required prompt → prompt;
else allow. Remembering an allow for one segment does not approve a neighboring
segment or its redirects. Routine segments can still run alongside an explicitly
approved higher-risk command when each independently clears its gate.

What people are asked about, how long they take and the limits for 1.0 are in
the [qualification baseline](../eval/evidence/permission-qualification.md).

Two floors bound even an explicit allow:

- A **remembered user allow** (session/project/global) auto-approves across
  autonomy ceilings — that's its purpose — but never a destructive-tier
  action outside yolo. Built-in default allows do *not* bypass the ceiling.
- The **structural floor**: an allowlisted program can't carry a dangerous
  redirect, a path that leads out of the project or a pipe-into-shell past the
  ceiling; structure is re-checked on the allow path. An approval for the exact
  command and working directory can remember that specific non-destructive
  action; the destructive floor remains.

### Managing rules

- `/permissions` opens an **interactive manager**: a single searchable list of
  command, file, HTTPS, sandbox, domain, MCP and hook rules,
  each shown with its lane, scope, decision, and id. `/` filters by pattern,
  scope, or decision; `d` / Delete removes the selected rule (persisted → deleted
  from storage; session → dropped from memory); Esc closes (clearing an applied
  filter first). Deleting a rule rebuilds the list in place.
- `/permissions list` prints the same rules as text — built-in counts, custom
  rules in priority order with ids, web-domain rules, and the recent
  **authorization ledger** (every decision with tier, effects, source, autonomy,
  and sandbox posture) — as a scriptable fallback. Requests the
  [approval reviewer](#approval-reviewer) looked at have their own list.
- The ledger keeps every high-risk and destructive decision until its session is
  deleted. Lower-risk decisions are kept only while they are among the session's
  newest 500 decisions.
- A high-risk or destructive action runs only after its record is saved, at
  `yolo` too. If saving fails, for example because the disk is full, the action
  is refused with the reason. Routine work goes on.
- `/permissions remove <id>` deletes a persisted rule by id.
- Rules persist in SQLite per project (plus a global scope); when no database
  is available, "always for project" degrades to a session rule.

## Approval reviewer

A second model can look at a request before Bonsai asks you. It allows that
request once, or leaves it to you with a reason. It is off by default. Turn it
on in the global `~/.bonsai/config.toml` and restart:

```toml
[permissions]
reviewer = "openai:gpt-5-mini"   # connection:model, or a /model shortcut letter
```

A project cannot set it. The model needs its own authorized connection.
Another model never takes its place.

The reviewer sees only requests that would otherwise ask you, and of those only
these:

| Request | Shown to the reviewer when |
| --- | --- |
| Shell command | `balanced` would run it unasked even without a sandbox, so this helps at `ask` and `conservative` |
| Change to files in the project | the whole diff can be shown |
| Anonymous HTTPS read with `curl` and similar, or WebFetch | the URL has no query except a page number, no port, and names no sensitive file |

Everything else goes straight to you, without a model call: leaving the sandbox
or a network exception, credential and other protected files, `git push`,
deploys and publishing, deletions, files outside the project, scripts and
inline code such as `python3 -c`, web searches, MCP tools and project hooks. So
does a request that matches a saved ask rule, holds a secret or an invisible
character, or is longer than 16,384 characters. A deny rule still refuses.

The reviewer cannot save a rule or raise the autonomy level. Its answer covers
one run: the same command later is a new request. Commands and diffs reach it as
untrusted data, without the conversation and without tools. A model can still
judge wrongly, so choose one you would trust with these requests. The request
goes to that model's provider.

You are asked as usual when the call fails, takes longer than 30 seconds, or
gives no clear answer. The prompt then says why. For a WebFetch domain, a status
line says it. In headless runs there is nobody to ask, so nothing is reviewed.

How many prompts can it remove? The tests count this on two recorded lists with
a mock model that allows everything it sees:

| Level | 255 listed requests, sandboxed | 40 everyday commands, open network |
| --- | --- | --- |
| `ask` | 79 of 252 prompts | 35 of 40 |
| `conservative` | 43 of 216 | 11 of 16 |
| `balanced` | 0 of 168 | 4 of 9, all web reads |
| `auto-accept` | 0 of 69 | 0 of 3 |

These are upper limits set by the code. They do not show how well a real model
decides. Most of the first list is meant to ask. The lists hold shell commands
only: at `balanced` the reviewer also sees edits to several files at once and
new WebFetch domains.

`/permissions list` shows each reviewed request with the model and its reason.
`/cost` counts the calls. They are part of the session's totals.

## Typed action plans (non-bash effects)

File mutations, MCP calls, web fetches, and other non-shell effects don't go
through command classification — each builds a typed **action plan** naming
its effects (workspace write, delete, truncate, multi-file write, protected
path, network, code execution, irreversible, …), each effect mapped to a risk
tier. The same verdict combiner then applies: explicit deny → deny;
remembered allow → auto-approve (destructive floor permitting); otherwise the
autonomy ceiling decides between auto-approval and a prompt. Every decision —
allowed, denied, prompted, bypassed — is recorded in the authorization
ledger and summarized in the [completion report](headless.md#the-completion-report).

## Headless behavior

Headless runs cannot answer prompts: any action that would prompt is
**denied** with a message pointing at `--autonomy`, `BONSAI_AUTONOMY`, or a
project allow rule. The `question` tool fails instead of blocking and tells
the agent to take the recommended option when the choice can be undone.
Sandbox escapes remain prompt-gated in headless mode at every autonomy level;
the interactive safe-retry exception never applies.

## Editor clients (ACP)

`bonsai acp` threads start at `ask` regardless of the saved level. The editor's
**Autonomy** selector can raise a thread only up to the level saved in the TUI
(`balanced` when none is saved); `yolo` is offered only to an operator who saved
it. ACP permission answers map to *allow once*, *allow for this session*, or
*reject*. No editor answer writes a persistent project rule, and anything
unrecognized is a denial. See [Agent Client Protocol](acp.md#permissions).

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Risk tiers & classifier | `src/tool/risk.rs`, `src/tool/risk/arguments.rs`, `src/tool/bash/reach.rs` |
| What is asked about, case by case | `src/tool/permission_cases.txt`, `src/tool/bash/qualification.rs` |
| Command tokenizing/segmentation | `src/tool/bash/command.rs` |
| Bash gate | `src/tool/bash/policy.rs` |
| Typed action plans & verdicts | `src/tool/action_policy.rs` |
| Permission rules & namespaces | `src/permissions/` |
| Approval reviewer | `src/approval_review.rs` |
| Autonomy holder | `src/yolo.rs` |
| Prompt plumbing | `src/interaction.rs` |
