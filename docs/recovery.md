# Recovery worktrees

Recovery worktrees are bonsai's Git isolation boundary: a mutating run
executes in a **detached managed worktree** seeded from an exact snapshot of
the source checkout, so the checkout you launched from is never modified
mid-run. When the run finishes you review the result and decide — merge it
back, keep it as a branch, or discard it.

## When isolation applies

- **Headless (`bonsai -p`)** — governed by `--isolation auto|worktree|off`.
  `auto` (the default) isolates mutating runs at `balanced`, `auto-accept`,
  and `yolo` autonomy. An automatic mutating run **outside Git refuses to
  start** unless `--isolation off` explicitly opts out of recovery.
  A resumed isolated run (`bonsai -c <id> -p …`) reopens the newest
  unmerged recovery worktree of that session instead of starting a fresh one,
  so it continues on top of its own earlier changes.
- **Interactive (TUI)** — the session works in the source checkout, even
  when another Bonsai session (TUI, `bonsai serve`, ACP) works there too.
  Resuming a session that already has a worktree reopens it. `--isolation worktree`
  always creates one, `--isolation auto` follows the saved autonomy level,
  and `--isolation off` opts out. Reload an isolated session from the
  original project using `bonsai -c <id>`. Session history, permissions, and
  peer identity stay attached to that project.
  [`bonsai work issue`](sessions.md#work-on-an-issue) creates one unless you
  pass `--isolation off`.
- **Web and server** — within one `bonsai serve`, a new session opens in a
  worktree while another of its sessions works in the checkout. Other Bonsai
  processes are not coordinated with: they share the checkout.
- **ACP** — sessions work in the checkout; resuming one that already has a
  worktree reopens it.

Only one process can resume a given recovery worktree at a time. If two
terminals open the same isolated session together, one is refused before
it can change the worktree or capture a result. Wait for the first run to
exit, then retry from the original project with `bonsai -c <id>`. The
operating system releases the lock even if the owner crashes.

The snapshot includes tracked, staged, unstaged, and untracked non-ignored
files, so the run starts from what you actually had, not from `HEAD`.

Recovery setup requires the workspace to have been **trusted** during an
interactive launch — internal Git snapshot operations must never activate
repository filters or hooks before that trust decision. See
[Security model](security.md#workspace-trust).

## The recovery CLI

When an isolated run finishes, bonsai prints a recovery id:

```sh
bonsai recovery list            # every managed result
bonsai recovery inspect <id>    # what changed, against what base
bonsai recovery diff <id> [--stat] [--path <file>]...   # the patch, or part of it
bonsai recovery merge <id>      # apply to the source working tree
bonsai recovery keep <id> [branch]   # preserve as a branch
bonsai recovery discard <id>    # drop it
```

Subagents that [write in parallel](agents.md#tasks-that-write) leave one result
each. `list` names the task and agent, and `inspect` adds how the task ended, its
checks, its tokens and whether the worktree was set up completely. A result that
builds on another can be merged once that one is merged, kept or discarded.

For [`/batch`](agents.md#split-a-goal-with-batch), check which repositories
the plan targets before choosing a recovery ID.

- **One project.** Merge, keep or discard the combined result. Its tasks
  are listed as merged and stay readable with `inspect` and `diff` until you
  decide. You settle any conflicts with your project.
- **Several repositories.** Each task has a [separate result](agents.md#tasks-in-another-repository).
  Check its repository and diff, apply prerequisites first and run any
  checks that need the changes together.

### Merge semantics

`merge` applies the reviewed result to the source **working tree** without
changing its Git index or `HEAD`. When the source still holds the content the
run started from, the result applies directly. When it has moved on — another
recovery was merged, you edited files, or you committed — bonsai three-way
merges the result onto the current source, with the run's starting snapshot as
the merge base. Edits on both sides to different files or different parts of
a file combine; a real conflict refuses the merge, names the files, and leaves
the source untouched. [Resolve it](#resolve-conflicts), or use `keep` to put
the result on a branch as it is.

This is what lets several parallel runs land one after another:

```sh
bonsai recovery merge <first-id>
git commit -am "land first"      # optional; merge never touches the index
bonsai recovery merge <second-id>
```

### Resolve conflicts

When you and the agent changed the same lines, decide each conflict where you
finish the work:

- **In the terminal,** press `c` in `/finish`. You see your project's version,
  the agent's and what both started from. `p` keeps the project's, `a` the
  agent's, `b` both, and `e` leaves both in the file for your own editor.
- **In the browser,** choose **Resolve conflicts** in Review. There you can also
  edit the lines directly.

A deleted, renamed or binary file has two answers: the project's version or the
agent's. You can also hand over whatever you haven't decided: `g` or **Ask agent
for the rest** sends the open conflicts to the agent as a normal message.

The result goes into the agent's worktree, together with everything else that
changed in your project meanwhile. Your project itself changes only when you
commit or merge afterwards, so you can run the checks in between. Lines left for
an editor or the agent are marked like Git's conflicts, and Bonsai won't commit
or merge a file until its markers are gone.

## Relationship to other safety layers

Isolation is one of three independent boundaries; it does not replace the
other two:

| Boundary | Question it answers |
| --- | --- |
| [Autonomy & permissions](autonomy-and-permissions.md) | May this action run without asking? |
| [Sandbox](sandbox.md) | What can the spawned command physically touch? |
| Recovery worktree | Can the run's file effects be reviewed before they land? |

A sandboxed, permission-gated run inside a recovery worktree is the highest
default posture for unattended work — this is exactly what headless `auto`
isolation at `balanced`+ gives you.

See also: [Headless mode](headless.md) for the flags,
[Troubleshooting](troubleshooting.md) for inspecting a run that went wrong.
