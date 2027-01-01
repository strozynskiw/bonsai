# Sessions

Every conversation is a durable **session**: transcript, model-facing
context, tool calls, usage ledger, plan, todos, and episode state persist in
SQLite and survive restarts. This page covers the session lifecycle,
persistence, resume, concurrent sessions, and budgets.

## Where sessions live

`$BONSAI_HOME/bonsai.db` (default `~/.bonsai/bonsai.db`) — SQLite in WAL
mode, permissions hardened (`0700` home, `0600` database). Ordered
migrations run at open; before applying pending migrations to an existing
database, bonsai snapshots it to `$BONSAI_HOME/backups/` and a failed
migration restores the snapshot automatically. See
[Compatibility](compatibility.md) for the upgrade/rollback contract.

What a session snapshot holds: the rendered transcript, the model-facing
context messages (resume-authoritative), tool calls with args/results/diffs,
compaction and episode records, read evidence, the per-turn usage ledger,
verification and self-review runs, plan and todos, and a full-text-searchable
copy of plain messages (powering `/search` and `recall`'s query mode).
Verification snapshots include each logical check's execution and delivery
workspace bindings, attempt timestamps, failure-signature history, final
result, and typed skip/block reason. An in-flight verification restored after
a crash or resume is converted to typed `interrupted` evidence rather than
left running.
Secrets never enter the database — credentials are stored by
[reference only](security.md#credentials).

## Work on an issue

`bonsai work issue <number|url>` starts a session for one GitHub issue. It
reads the issue, discussion and linked milestone with the
[GitHub CLI](https://cli.github.com),
opens a [worktree](recovery.md) and sends the first message for you:
`Work on [Issue #30]. …`. A number means the repository of the current folder.
Pass `--isolation off` to work in the checkout itself.

The generated request asks Bonsai to identify
acceptance criteria, reproduce bugs, implement the change and review the
diff. It uses the project tests selected by **Run checks**, or the build if
there are no tests. If neither is configured or detected, it needs a
recognized check run in the project folder. Use
`[verification].test` in `.bonsai/config.toml` for custom commands.

Run each check separately from the project root for the clearest result.
If the configured test is `node check.mjs`, Bonsai also recognizes
`node check.mjs && git diff --check && git diff` when the whole command
succeeds on the same files. The permission prompt still shows the full
command. If it fails, run the test alone to distinguish a test failure
from a problem in the diff. Checks that need test counts or other
output from the runner still need their own command.

A file read alone cannot finish an issue. Bonsai looks for a change that
survived in the worktree, or an explanation after inspection that the fix
is already present. Both need fresh check results. If the agent answers
early, Bonsai can return it to the missing work twice. An unresolved
request stays incomplete or unverified. Editing the draft into a question
lets you discuss the issue without starting this workflow.

If you interrupt the task, reopen it from the original project with
`bonsai --continue <session-id>` and type `continue`. Bonsai keeps the
open issue's requirement for fresh checks. A prior file edit can count
when its contents still match what Bonsai wrote in the same workspace.
If that evidence is missing, inspect the changes before deciding whether
any work remains. Starting a different task ends the issue workflow.
Older sessions created without this record cannot recover it from the
issue title or message text.

Before publishing, inspect `/changes` and compare the result against the
issue. A passing local check cannot confirm CI, a deployment or production
health. For each of those, verify the revision and the result separately.

- **The issue is other people's text.** The model gets it as untrusted data
  beside your message. It gives no permission, attaches no files, and does not
  count as something you asked for. Milestone context stays in the same
  untrusted block, with a separate 4 KiB limit. Links pasted into the
  discussion are never opened automatically.
- **Long discussions are shortened.** The newest comments are kept, and the
  message says how many were left out.
- **The issue is only read.** Nothing is posted, pushed or closed until you
  confirm it. Before the push, Bonsai records approval for the branch,
  destination and commit in the session. If the record cannot be saved,
  publication stops. Approval remains visible in the authorization log
  even if GitHub later refuses the draft. Check the
  target repository and base on the **Updates** line. An existing pull
  request can target a different branch from the default. If the target
  changes before confirmation, review the updated form and confirm again.
  If it changes during the push, the commit may already be on the remote.
  Bonsai stops before requesting a new draft. Reopen `/pr` and check the
  destination before continuing.

When the work is done, `/finish` commits it and `/pr` opens a draft pull
request. The commit message and branch start from the issue's title. The
description ends with `Closes #30` and the results of the checks that ran on
the final files. The form shows the text before anything is sent. The issue
closes when the pull request is merged into the default branch.

The terminal and browser `/finish` previews count project checks for the
current files. They use the test commands or, if there are none, the build
commands. Running the formatter twice still covers only one command.
If you see `1/2 checks passed`, press Escape and run the missing check.
Reopen `/finish` to see the updated count.
If the project has no test or build commands, the preview can show
the last individual check in this folder. For example, the label
`last check passed` covers only that command and the current files.
A later failure or skipped check replaces the earlier result.
In the browser, **Current files** describes the whole workspace when you
opened Finish. Reopen it after further edits. The recorded diff and the
last run describe what the agent saw earlier. Selecting only some files
does not verify that subset.

A worktree can differ from the proposed commit, for example when someone
adds a test on the destination branch. **Commit unverified** means the
checks cover only the worktree. After saving, run `bonsai recheck --all`
to test a clean copy of the commit.

Reopen **Comments & finish** in a saved chat to continue from its last
commit. **Open pull request…** checks the destination.
You can leave unrelated edits alone. **Not now** returns to the saved
commit. If the branch has moved or disappeared, inspect it before you
continue. Bonsai will not substitute another commit for the one you saved.

In the terminal, use the arrows or Page Up and Page Down to read a
long draft. Home and End take you to the top and bottom. Check the
closing line and the test results. Press `e` to edit the title, Enter
to review it again, and `Y` only when you want to send the draft.
Escape leaves the preview without pushing.

More work in the same session goes on the branch it already made. `b` in the
`/finish` form chooses a new branch or the current one instead.

A worktree needs a trusted project. If the project is new to Bonsai, start
`bonsai` there once and answer the trust question first. Without a connected
provider the request waits in the message box.

The terminal preview and the browser show GitHub
checks only for the exact commit under review. An open draft can have no
results yet, even if an earlier commit passed. While you view the chat,
Bonsai checks again once a minute, up to three more times if no results
appear. It keeps checking while a job is pending. Choose **Refresh** in
**Comments & finish** to check again yourself.

If the push succeeds but Bonsai cannot save the pull request link,
copy the URL from the receipt. Open it to review the change. The
session may not show checks for this pull request. You do not need
to push the commit again.

## Repair a failed check

Open `/pr` in the session that owns the branch. Press `f` to repair a
failed check now. Press `w` to wait for one failure or unresolved inline
review comment. Keep the form open. Esc stops the watch. It checks at most
once a minute for ten minutes, starting immediately.

- **One cause at a time.** The watch compares diagnostics from up to three
  failed jobs and groups matching failures. When checks have no failures,
  it reads the latest reply in each of the 50 newest inline threads on
  changed lines. Resolved, outdated, hidden and superseded comments are
  ignored. Logs and comments reach the model as untrusted text.
- **Start clean.** Bonsai checks the open PR against the local commit and
  refuses a dirty checkout. It stops on a repeated cause, even after a
  push, and waits at least five minutes between attempts on the same PR.
- **Review the repair.** The agent tries to reproduce the problem, makes a
  small change and reruns the checks. Commands that could change files
  and edits outside the PR ask for one-time approval. Delegation and
  background commands are unavailable during a repair.
- **Choose when to publish.** Inspect `/changes`, commit to the same branch
  with `/finish`, then confirm the push with `y` in `/pr`. Start another watch
  when you want feedback on that commit.

Only GitHub Actions provides step logs here. For another CI service, Bonsai
gets the check's name and link.

## Review a pull request

`bonsai review --pr <number|url>` reviews an open GitHub pull request with your
connected model and prints what holds up. Run it in a clone of the repository.
Add `--model MODEL` to use another model once.

1. **Read.** The pull request, its discussion and its files are fetched with
   Git and the [GitHub CLI](https://cli.github.com). Your branch, index and
   files stay as they are.
2. **Review.** One reviewer reads the changes. Large ones, and those that touch
   things like sign-in, permissions, payments, migrations or CI, get three:
   logic, security and tests. They also get a list of
   [what else the change may affect](agents.md#what-else-a-change-may-affect).
3. **Check.** Findings that quote code that isn't there are dropped. A fresh
   reviewer then compares the rest with the code, merges repeats and drops what
   it can't confirm or what the discussion already says.
4. **Post, if you want.** In a terminal, Bonsai asks whether to post the
   findings as inline comments. After your `y`, Bonsai checks that the pull
   request is still open and still points to the commit you reviewed. If it
   changed, nothing is posted.

Reviewers can only read and search the pull request's files. They run nothing,
have no network access, and treat everything in the pull request as untrusted
data. That includes its `AGENTS.md`. Tests are read, not run.

The command ends with exit code 1 when a reviewer or the final check gave no
usable answer. The review is saved as a session, with its cost.
Before posting, Bonsai records your approval with the pull request URL and
reviewed commit. If the record cannot be saved, it stops. An approval alone
does not show that GitHub received the review.

## Check a finished change again

A check can pass only because of a file that was never committed.
`bonsai recheck [session-id]` runs the project's checks on a clean copy of the
commit that `/finish` made, and shows both results together. Without an id it
takes the project's last finished session.

```sh
bonsai recheck --all
```

```
| Check          | When the agent finished          | Clean copy of 1f0dc6d4aa |
| -------------- | -------------------------------- | ------------------------ |
| `cargo clippy` | out of date: files changed later | passed                   |
| `cargo test`   | passed                           | failed                   |
```

The report also has the changed files, what the session cost, the output of
failed checks and what is still uncertain. Use `--format json` or
`--output report.md` to pass it on. Credentials are removed.

- **You pick what runs.** In a terminal it asks, or use `--all` or
  `--check <name|command>`. Only the [checks of the project](configuration.md#verification)
  can run, and only in a trusted project. Other commands from the session are
  shown, never run.
- **Checks can't change your files.** They run in the [sandbox](sandbox.md),
  which lets them write only to the copy, temporary folders and package caches.
  Your deny rules apply. Without a sandbox it asks first, and does nothing
  outside a terminal.
- **The copy starts empty.** It has no build cache, ignored files or
  submodules, so the first build takes longer. A check may take 15 minutes. The
  copy is deleted afterwards.

The clean copy runs the configured command with its
original quoting, spaces and line breaks. Use `--check "Configured test 2"`
to select a multiline test by name. Reports show line breaks as `\n`.
If a previous version collapsed spaces inside a quoted argument or joined
two lines, rerun the original checks before relying on those results.

A runner that exits successfully can still leave
a check **inconclusive**. For example, `python3 -m unittest` may skip
every test if the clean copy lacks a fixture. Read the runner output,
restore the missing setup and run `bonsai recheck --all` again. The
original result stays in its own column. Rerun older checks if you
suspect a skip. Saved results from older versions lack that detail.

After saving a combined `/batch` result, the report and draft PR use the
checks from the combined checkout. A passing test on the original project
cannot replace a failure there. If a replay changes the files, or an older
save cannot be matched to its checkout, run `bonsai recheck --all` to test
the saved commit. The clean-copy result stays in its own column.

The report lists the same command in different
directories separately. For example, a pass in `child/` cannot replace
a failure at the project root. Only the root row gets the clean-copy
result. JSON adds a relative `directory` to subdirectory rows. If Bonsai
cannot confirm the original inputs, the report says **final files
unverified** (`blocked` in JSON). A known file change is **out of date**.

The command ends with exit code 1 if a chosen check didn't pass. Results stay
with the session. The first `/pr` for that commit adds them to the description.

## Rewind a prompt

`/rewind` lists up to ten recent prompts submitted while the current session was idle.
Use **c** to restore code, **v** to restore conversation, or **Enter** to
restore both. Headless `bonsai -p '/rewind'` restores both for the latest
checkpoint, and accepts a `code` or `conversation` argument. Use `-c <id>`
to select a past session. JSON output reports the session ID and the
rewind result in a `rewind_completed` record.

Code rewind restores file changes recorded by Bonsai's file tools in a
trusted Git worktree. It preserves staged changes and unrelated edits and
refuses on overlapping newer edits or workspace changes it could not
attribute safely. Running a shell command during a turn makes its code
checkpoint unavailable because shell writes bypass the file journal. Rewind
also refuses a restore if Git would change the file’s Unix permissions.
Conversation rewind remains available in either case. It also rolls back the
episode ledger so later work cannot turn up in recall. A code-only rewind
keeps the conversation and its episodes. Older checkpoints without a ledger
can retain archives through matching markers in the saved conversation.
Rewind requires the session and its background work to be idle.

After a conversation rewind the removed prompt is back in the composer, ready
to edit and send. Text you already typed stays instead, and a prompt with
images is not brought back.

## Fork a session

`/fork` tries another approach without losing this one. It lists the same
recent prompts as `/rewind`. Pick one with **↑/↓** and press **Enter**.
Bonsai closes and reopens in a new session that keeps everything before that
prompt. Its files are a separate Git worktree copied from the project checkout,
including uncommitted changes. An older prompt copies less conversation; it
does not roll back files. The prompt you picked waits in the composer until the
fork has its first turn, as after a rewind.

- `/resume <id>` or `/sessions` moves between a fork and its parent. Bonsai
  reopens itself when the other session works in a different folder. Stop
  background work first.
- `/sessions` labels each fork with its parent, such as `fork of #12`.
- A fork starts with fresh usage and no goal, plan or todos. The model is told
  the fork's own folder, so expect the provider to read the shared history
  again once instead of taking it from its cache.
- Changes in the fork's worktree reach your project only when you apply them;
  see [Recovery](recovery.md), also for
  [changes that conflict](recovery.md#resolve-conflicts). Changes in another
  session's worktree are not copied into a fork.

Forking needs a trusted Git project and an idle session. On Windows the terminal
closes and shows the command that opens the fork. The
[web UI](server.md#recovery) has the same feature.

## Lifecycle

- **Start** — a session row is created per project with a fresh
  conversation cache key (the prompt-cache route; see
  [Models](models.md#prompt-cache-shaping)). TUI startup reserves a
  `lifecycle_only` identity for peers; authorization and model selection
  classify it as `provider_probe`. The first meaningful user, provider, tool,
  or plan activity atomically promotes the same identity to `task`.
  Startup-only snapshots cannot receive task, todo, verification, review,
  or episode evidence and do not enter task-quality metrics.
- **Persistence cadence** — the TUI flushes changed snapshot groups every
  500 ms off the input thread; each group (transcript, context, usage, plan,
  …) has a content signature so unchanged groups are skipped, and all
  changed groups commit in one transaction. A final synchronous flush runs
  at shutdown. Headless persists at run end (and on failure paths).
- **Heartbeat** — a background task stamps liveness every 3 s, separate from
  content updates so `/resume` ordering stays content-recency-based. An
  **active-run timer** accumulates foreground execution time for the
  session-time budget; a crashed segment is recovered only up to its last
  heartbeat.
- **Titles** — the agent sets one via `set_session_title` (also an
  [episode](context.md#task-episodes) boundary hint); otherwise the first
  user prompt seeds a derived title.
- **End** — `/quit` completes the session. In the terminal, `/clear` and
  `/new` save the current conversation and open a fresh session with its
  own cache key, empty history and blank plan. If the save or switch
  fails, your current chat and plan stay open. Check the files on disk
  and run `/doctor` before trying again. Bonsai does not repeat the last
  task. After a crash, unfinished sessions become *interrupted* at startup,
  excluding rows with a fresh heartbeat (that's what makes concurrent
  sessions safe). Terminal reasons — including typed budget exhaustion — are
  recorded on the row, not reported as generic failures.
  Retention removes only a newly classified, cleanly completed unused identity
  without peer, authorization, recovery, or saved-plan evidence. Crashes and
  ambiguous historical rows remain available for diagnosis; migration never
  deletes them.

## Browse and archive

Run `/sessions` to browse earlier tasks in this project, newest activity first.
The current session stays out of the list. Use **↑/↓**, **Page Up/Down** or
**Home/End** to move. Press **/** to filter by title, model or an ID such as
`#42`. **Enter** keeps the filter and returns to navigation. **Esc** cancels
the edit. **Tab** switches between Recent and Archived with the same filter.

- In **Recent**, press **a** to archive the selected session or **Enter** to resume it.
- In **Archived**, press **a** to restore the session without opening it,
  or **Enter** to restore and resume in one step.
- **p** opens project history. Projects with the same name show enough of
  their parent path to tell them apart. **Enter** or **→** shows the sessions
  and their latest outcomes. **Esc**, **←** or **Backspace** goes back one
  level. Returning to the current project restores the tab, filter and
  selected session if it still exists. **q** closes the browser.
- **d** (or **Del**) opens a separate confirmation for permanent deletion. On the
  project list this covers all saved task sessions in the selected project,
  including archived sessions. **Esc** cancels the confirmation.

Archiving preserves the conversation, task outcome, checkpoints and original
activity time. Archived sessions remain searchable with `/search` and visible
in project history. A session in use by another process cannot be archived.

### Automatic cleanup

Finished sessions stay until you delete them. To remove old ones automatically,
set **delete old chats after** in `/settings`, or **Settings → Project → Old
chats** in the app, to 14, 30 or 90 days. The choice covers every project.
Bonsai applies it at the next start, and a running server once a day.

Only sessions whose last status is completed go. Archived or open sessions,
unfinished goals, queued starts and unmerged worktrees always stay, so archive
a session to keep it. Project files and saved plans are never touched.

## Resume

- `bonsai -c` resumes the latest session for the project; `bonsai -c <id>`
  a specific one. `bonsai sessions` lists the ids, newest activity first;
  `--limit <n>` shows more than 20 and `--json` is for scripts. In the TUI, `/sessions` lists, `/resume [id]` resumes,
  `/forget <id>` deletes, `/search <query>` searches message history.
  Both `bonsai -c` and `/resume` without an ID skip archived sessions.
  An explicit ID restores an archived session on successful resume.
  Normal session lists and latest-session resume include task sessions only.
  `/sessions all` shows diagnostic classifications, including startup/configuration
  identities and `legacy_unclassified` rows whose history cannot prove task work.
  An explicit session id remains available for inspecting or resuming retained
  diagnostic history.
- If the last attempt failed while saving its result, the previous saved
  answer can still be the last one in the transcript. The terminal shows
  “Last result unsaved. Check files.” on resume. Reopening the chat after
  a server restart shows a separate warning. Inspect your working tree
  before sending a new request. An edit may already be on disk. Bonsai
  does not repeat the failed attempt or retry the previous answer.
- If a session save fails while you work, review the files on disk.
  An edit can succeed before the database write fails. Run `/doctor`
  and check disk space before retrying. A missing turn checkpoint means
  that turn is unavailable in `/rewind`. A missing code checkpoint means
  you need to inspect the edits yourself before rewinding.
- In `/plans`, **Load clean** starts a separate planning session with
  the saved canvas. **Load session** reopens the original conversation
  when available. Finish or cancel queued work first. If the switch
  fails, your current chat stays open. Run `/doctor` if prompted, then
  reopen the picker to try again.
- A failed `/save` leaves the plan on the canvas. Check `/plans` for the
  latest version before trying again.
- A resumed session **pins** its stored provider, model, and reasoning
  (headless ignores `BONSAI_PROVIDER` on resume; `--model` can still
  override for that run), and restores its conversation cache key so the
  provider-side prompt cache stays warm.
- Resume refuses cross-project targets and **live** targets (a session
  another process is actively heartbeating). The full target runtime is
  prepared before any durable mutation, so an invalid resume has no side
  effects; the switch itself is one atomic transaction that also re-attaches
  any active recovery workspace.
- `/resume` and `/sessions` close and reopen Bonsai when the chosen session
  works in a different folder, such as a [fork](#fork-a-session). On Windows
  they show the command to run instead.
- Interactive PTYs and background tasks are process-local: a resumed session
  marks previously running ones as lost rather than pretending to reattach.

## Peer sessions

Multiple bonsai processes can work in one project root concurrently:

- **Identity and liveness** — each process is identified by its active
  session; peers are the other live sessions of the same project (heartbeat
  within 15 s). The status line shows waiting peers.
- **Reads are optimistic** — they never wait for a lease. **Mutations
  serialize** through a project-wide write lease (30 s, background-renewed)
  with the lease row id as a fencing token: a stale owner fails its final
  commit with a re-read-and-retry hint instead of clobbering newer work.
- **Coordination** — the `peers` tool lists live peers, sends bounded,
  redacted, rate-limited messages (≤6,000 chars, ≤30/hour), registers a
  one-shot **wake-when-done** on another session (mutual waits are refused;
  auto-wakes are hop- and rate-limited to prevent loops), and takes advisory
  **claims** on work areas. Message delivery uses durable per-consumer
  leases, so a crash never drops or double-delivers a message.
- `/peers` shows a live read-only view. Per-session changed-file records
  attribute concurrent edits correctly (the self-review pass subtracts
  peer-attributed paths from its diff).

## Budgets

Hard limits are **off by default**; enable presets in `/settings` or pass
headless flags (flags override saved values for that run). Session **soft
alerts** ship conservative defaults — $5 exact cost, 10M billed tokens, 250
provider turns, 2h active time — that warn before submit once reached
("Continue once", or raise/disable a threshold under `/settings` → Session
alerts). The defaults apply until you save a budget of your own, and a saved
budget always wins, including an explicit `off`. When any turn lacks pricing,
the cost alert is disabled and reads `unknown` while the token, turn, and
time alerts keep warning.

**Per-run** (reset each run): `max turns`, `run time`, `generation` (per
provider attempt), `output` (streamed chars per attempt), `tool time` (per
tool call — a stalled call is cancelled without killing the run).

**Parallel agents** in `/settings` limits independent foreground delegations
to 1–5 at a time (default 5). Choose 1 to run them serially. Each group
splits the remaining session tokens and cost equally, with any remainder
assigned in request order. Unused shares become available to the next group.
Each child keeps its own timeout and shares the parent deadline.

Bonsai checks the child's share and the group's reported spend before the
next provider request. Responses already in flight can exceed a limit.
If usage or pricing is missing for a configured limit, subsequent groups
run serially until exact accounting is available. Detached subagents are
unavailable with either spending limit enabled.

**Per-session** (cumulative across resumes, consuming the persisted ledger —
including output from failed provider retries): `session tokens`, `session turns`,
`session output`, `session compute` (the [selected clock](timing.md) — active
compute by default, so permission and `question` waits do not exhaust it),
`session cost`.

- Session budgets are checked before each provider call; the cost limit uses
  cache-aware pricing and stops before the next call **only while every
  contributing turn has exact usage and pricing** — otherwise the completion
  report discloses that exact enforcement was unavailable.
- Exhaustion preserves partial work and the resumable session, records the
  typed reason (`max_turns`, `session_cost`, `provider_rate_limit`, …) in
  SQLite, and — in headless JSON — emits `status: "budget_exhausted"` with a
  typed `budget_exhaustion` object. See [Headless mode](headless.md).
- A session time limit names the clock it charged, and `max_run_seconds` stays a
  per-run **wall** deadline under either policy, so excluding waits can never
  let a run continue unbounded. `BONSAI_TIMING_POLICY=wall_clock` opts into
  charging the waits too; see [Runtime timing](timing.md).

## The usage ledger and `/usage`

Every provider response is one ledger turn: lane (parent / subagent /
self-review / compaction), tokens (prompt, completion, cache read/write),
cost and a no-cache baseline cost (their difference is the cache saving),
finish reason, latency and time-to-first-token, cache-route telemetry
(expected vs actual cache-read percent, prefix hashes, rewrite events), and
inspection counters. Subagent turns keep their own lane and per-turn model
identity while folding into session totals.

- `/usage` — the cross-project analytics dashboard (activity, models, cost,
  sessions, tools, cache tabs plus a heatmap).
- `/perf` (alias `/cost`) — the current session's performance/usage report.
- `/ctx` — where the context window itself is going; see
  [Context management](context.md).

Cost math is honest about unknowns: turns without pricing flag the session's
cost as inexact, and dashboard totals are floors, with unknown-cost turns
counted separately.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Database, migrations, backups | `src/storage/mod.rs`, `migrations/` |
| Session rows & resume | `src/storage/sessions.rs`, `src/tui/run/persistence/restore.rs` |
| Forks | `src/recovery/fork.rs`, `src/storage/rewind.rs`, `src/tui/reopen.rs` |
| Snapshot writer & flush ordering | `src/persistence/writer.rs`, `src/persistence/flush.rs` |
| Peers & workspace leases | `src/peer.rs`, `src/storage/peers.rs`, `src/storage/workspace_locks.rs` |
| Budgets | `src/run_budget.rs` |
| Usage ledger & dashboard | `src/agent/usage_ledger.rs`, `src/storage/usage_stats.rs` |
