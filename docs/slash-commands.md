# Slash commands

Complete reference for the `/command` surface. Typing `/` in the composer
opens the command completion popup; `Tab` completes names and arguments. A
mistyped command is never sent to the model; the error names the closest match.

With only `/` typed, the popup shows the everyday commands and your
[custom ones](#custom-commands). Keep typing to search all of them by name or
description. `/help` lists everything, in the order of this page.

Everyday commands: `/help`, `/ctx`, `/work`, `/btw`, `/new`, `/resume`, `/rewind`,
`/compact`, `/quit`, `/model`, `/mode`, `/settings`, `/changes`, `/review`,
`/finish`.

**Headless** marks whether the command also works in `bonsai -p "/command"`.
There it prints its result and exits without a model call, and most commands
need no connected provider. A command marked "no" changes or shows a running
session, so it only explains what to use instead. See
[Headless mode](headless.md#slash-commands).

## Help and reports

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/help` | — | command list popup | yes |
| `/keys` | — | keyboard-shortcut popup | yes |
| `/ctx` | `[size [200k\|automatic]]` | see and free what fills the context, or set its size (see [Context](context.md#ctx)) | yes |
| `/episodes` | — | inspect task history and outcomes, press **r** on an archive to draft a recall request | no |
| `/perf`, `/cost` | — | session performance and usage report; `/cost` puts usage and cost first | yes |
| `/work` | — | the session's tasks, file changes, checks and results (also `F9`) | no |
| `/btw` | `<question>` | ask about this chat without adding the question or the answer to it. It works while the agent runs, uses no tools and counts toward the session cost. `/btw` alone shows the last answer again | no |
| `/find` | — | find text in this session's messages, tool output and patches (also `F7`) | no |
| `/usage` | — | cross-project usage dashboard (6 tabs + heatmap) | no |
| `/doctor` | `[json] [online]` | runtime diagnostics ([Troubleshooting](troubleshooting.md)) | yes |
| `/bug` | `<description>` | prepare a bug report that you check before sending | yes |
| `/update` | — | check for the newest signed release and install it in the background; outcome lands in the chat (CLI: `bonsai update [--check]`) | no |
| `/whats-new` | — | reopen this release's highlights, shown once after an update | no |

## Conversation and session

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/new`, `/clear` | — | rotate to a fresh session (new cache key; episodes/plan cleared) | no; each run is a new session |
| `/resume` | `[id]` | resume a saved session (bare = latest prior) | no |
| `/rewind` | — | restore code, conversation, or both to before a prompt | [yes](sessions.md#rewind-a-prompt) |
| `/fork` | — | continue from before a prompt in a new session with its own worktree ([details](sessions.md#fork-a-session)) | no |
| `/sessions` | `[all]` | list task sessions; `all` shows diagnostic identities | no |
| `/rename` | `[<title>]` | rename this chat. The agent keeps a title you chose. Without a title, the current one is ready to edit | no |
| `/forget` | `<id>` | delete a saved session | no |
| `/search` | `[query]` | search messages across saved chats in all projects. Omit the query to open the search box | no |
| `/retry` | `[shortcut]` | retry the latest user turn, optionally on a shortcut model | no |
| `/goal` | `[status\|pause\|resume\|clear\|<objective>]` | manage a persistent session objective and foreground work | no |
| `/questions` | — | reopen a pending question, preserving its deadline | no |
| `/compact` | `[preview] [target=<tokens>] [fallback\|provider\|deterministic]` | compact context now / preview the plan | yes, with `-c` |
| `/copy` | `[all]` | copy focused row / entire transcript | no |
| `/select` | — | toggle copy mode: release the mouse for native terminal selection (also `Ctrl+G`) | no |
| `/quit` | — | exit | no |

### Persistent goals

`/goal Implement export with CSV and JSON formats, with tests` establishes an
objective and starts work. `/goal` or `/goal status` shows the objective, state,
stop reason, session usage, and pending work. A later `/goal <objective>` replaces
the objective; ordinary messages provide corrections, additional requirements,
or status requests while preserving it. Use `/goal set <objective>` when the
objective itself is a reserved word such as `pause`.

`/goal pause` interrupts foreground work and prevents further goal continuation.
`/goal resume` explicitly starts another attempt from the existing workspace and
context. `/goal clear` stops goal work and removes the current objective while
retaining history and evidence. Pausing and clearing work while the agent is
busy. A replacement starts after the previous foreground task releases its
slot. Esc and Ctrl+C retain their existing interruption semantics; interrupted
goal work is paused. Esc with staged steering continues the same goal under
the replacement turn. Detached children retain their existing independent
lifecycle. Pausing holds queued steering until resume; replacement or clear
retires it with a transcript notice.

Goals survive compaction, model/provider changes, and session restoration.
Restoring an active goal pauses it; opening a session never starts it silently.
Existing turn, token, cost, and time limits still apply, including cumulative
session usage. An exhausted goal reports a limited state; it cannot be resumed
by bypassing that state. Inspect its limits and evidence before establishing a
new attempt. The agent must explicitly claim that the full objective is complete;
the normal structured completion and verification gates still apply. A progress
report alone does not complete a goal. If repeated reports add no new progress,
Bonsai pauses the goal with a reason; inspect it with `/goal status` and use
`/goal resume` to try again.

A coding goal can use foreground subagents for substantial, independent work
when the session has room. Ask for solo work to keep it in one agent. Helpers
can inspect independent parts while the parent integrates findings. Authorized
parallel writers use separate worktrees and writable paths. Use the existing
Review or recovery controls to resolve saved changes before resuming the goal.
An unapplied result still waiting for review or a failed required check keeps
the goal open. For a reviewed split that starts only with your approval, use
the experimental `/batch` command.

A question does not stop the agent: it goes on with work that does not depend
on the answer, with or without a goal. Questions while planning wait for you.
In goal mode, unanswered questions assume the recommended option after
60 seconds; the model may specify a timeout from 1 to 3600 seconds and a
different recommended option. Without a goal they wait for you, unless you set
[a limit yourself](configuration.md#questions). The result states whether you
answered or the deadline selected an assumption. Press **Tab** to hide a question and
continue typing; `/questions` reopens it without restarting the timer. **Esc**
cancels the question. Before delivering a final answer, the agent waits for any
outstanding background questions. Permission and sandbox prompts always keep
their explicit approval requirements.

## Models and providers

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/model` | `[number \| model \| connection:model \| letter]` | switch the **active mode's** model (bare `/model` or `/models` opens the picker); coding and plan each keep their own selection ([per-mode models](models.md#per-mode-models)) | yes |
| `/<letter>` | — | switch to the model+effort bound to that letter ([shortcuts](models.md#model-shortcuts)) | yes |
| `/authorize` | `[provider]` | authorize a provider (bare = picker; `Ctrl+P` cycles credential store) | yes |
| `/unauthorize` | `[provider]` | remove an authorization | yes |
| `/providers` | `[list\|add\|edit <id>\|remove <id>\|enable\|disable <id>]` | manage connections | yes |
| `/wizard` | `<provider-id>` | same as `/providers add` | no |
| `/refresh` | — | refresh model catalogs and provider lists | yes |

## Autonomy, safety, settings

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/mode` | — | runtime-posture picker (autonomy + self-review + sandbox axes) | no |
| `/autonomy` | `ask\|conservative\|balanced\|auto-accept\|yolo\|status` | set the [autonomy level](autonomy-and-permissions.md#autonomy-levels) | no; use `--autonomy <level>` |
| `/yolo` | `[on\|off\|status]` | bare toggles yolo↔ask | no; use `--autonomy yolo` |
| `/sandbox` | `[on\|off\|net on\|net off\|status]` | [command confinement](sandbox.md) | no; set `BONSAI_SANDBOX` |
| `/self-review` | `auto\|on\|ask\|off\|status` | the [self-review pass](agents.md#self-review) | no; set `BONSAI_SELF_REVIEW` |
| `/settings` | — | the settings screen | no |
| `/smol` | `[on\|off\|status]` | [short prompt and 7 tools](context.md#work-modes) for small models | no; use `--mode smol` |
| `/tiny` | `[on\|off\|status]` | [a few sentences and 4 tools](context.md#work-modes) for very small models | no; use `--mode tiny` |
| `/serenity` | `[on\|off\|status]` | calm transcript view ([TUI guide](tui.md#serenity-mode)) | no |
| `/add-dir` | `[<folder>\|remove <folder>]` | open a [folder outside the project](tools.md#folders-outside-the-project) for reading, or close it again; without a folder, list the open ones | no; use `--add-dir <folder>` |
| `/permissions` | `[list\|remove <id>]` | list rules, the authorization ledger and what the approval reviewer decided; remove a persisted rule | no |

## Modes, plans, review

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/start` | — | hand the current plan to the coding agent (also `Alt+I`) | no |
| `/batch` | `[goal]` | experimental: draft the goal as separate tasks, then run them in parallel after you approve ([details](agents.md#split-a-goal-with-batch)). Without a goal, run the current plan that way | no |
| `/continue` | — | resume phased plan implementation from the next pending phase | no |
| `/save`, `/discard`, `/new-plan` | — | save / discard / reset the plan canvas | no |
| `/plans` | — | saved-plans picker | no |
| `/export` | `<path>` \| `session [path] [--json] [--reasoning]` | export the plan to a file; `session` writes the redacted transcript (default `bonsai-session-<id>.md`, `.json` path or `--json` for JSON, same output as `bonsai export`) | no |
| `/changes` | — | walk through the recorded edits, code first ([TUI guide](tui.md)) | no |
| `/review` | — | read-only review of pending changes (scope picker: uncommitted / last commit / branch) | no |
| `/review external` | `[id] [--scope changes\|staged\|last] [--approve CODE] [--question TEXT]` | List ACP reviewers or preview a patch for [Goose](external-review.md#review-with-goose). Repeat with the preview code to launch. | no; use `bonsai review external` |
| `/security-review` | — | read-only security audit of uncommitted changes | no |
| `/test`, `/build` | — | run the [verification profiles](configuration.md#verification) | yes, as an agent run |
| `/finish`, `/commit` | — | commit finished work, or the combined result of `/batch`: the session's files are ticked and your own edits are not; pick the message and branch, `Enter` commits, `p` also continues to a pull request. When a worktree's change conflicts with your project, `c` [settles it](recovery.md#resolve-conflicts). Runs Git itself with your name, hooks and signing, without a model call | no |
| `/pr` | — | show where the session's branch would be pushed, then push it and open a draft pull request (or update the open one) only after `y`. When a check failed on the open pull request, `f` asks the agent to [repair it](sessions.md#repair-a-failed-check). A session started with [`bonsai work issue`](sessions.md#work-on-an-issue) adds `Closes #<number>`. Needs the [GitHub CLI](https://cli.github.com) signed in | no |
| `/pure` | `[on\|off\|status]` | [chat without tools](context.md#work-modes) for this session; turning it off returns to the mode you had | no; use `--mode pure` |

## Agents, tasks, peers

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/agents` | `[new\|init]` | combined agent/subagent manager; `new` opens the composer wizard | yes (list/init) |
| `/subagents` (alias `/subtasks`) | — | live subagent view (also `Alt+S`) | no |
| `/tasks` | `[stop <id>]` | list/stop background tasks, PTYs, background subagents (also `Alt+T`) | no |
| `/peers` | — | live view of other bonsai sessions in this project | no |

## Extensibility

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/config` | `[validate \| edit [project\|global]]` | merged [config](configuration.md) view / re-validate / file paths | yes |
| `/mcp` | `[import [<s>... \| all] \| tools\|enable\|disable [--session]\|reload\|revoke <s> \| auth <s> [store] \| callback <s> <url>]` | [MCP servers](mcp.md) | yes, except `auth`, `callback` and `reload` |
| `/hooks` | `[enable\|disable\|test <name>]` | [hooks](hooks.md) | yes: list and `test` |
| `/skills` | `[disable\|enable <name>]` | [skill](skills.md) manager | yes |
| `/skill` | `<name>` | load one skill into context | no; name the skill in the prompt |
| `/memory` | `[<name> \| forget <name>]` | [memory](memory.md) manager | yes |
| `/remember` | `[project] <fact>` | pin a memory | yes |
| `/init` | — | generate a starter `AGENTS.md` (won't overwrite) | no |
| `/lsp` | `[restart <path>]` | show language server status or restart the server that owns `<path>` ([Language intelligence](language-intelligence.md)) | no |

## Custom commands

A markdown file becomes a reusable prompt: `.bonsai/commands/review-pr.md`
is `/review-pr`. Running it submits the file's body as an ordinary user turn,
so it goes through the normal model, budget and permission path.

```markdown
---
description: Review a pull request
argument-hint: <pr-number>
---
Review pull request $ARGUMENTS. Check correctness first, then tests.
```

- **Where.** `<project>/.bonsai/commands/`, `.claude/commands/`,
  `.agents/commands/`, then `$BONSAI_HOME/commands/` (global). A project
  command shadows a global one of the same name; a `.disabled` file in any of
  these directories suppresses names, as for other
  [resources](configuration.md#resource-directories).
- **Names** come from the file name: lowercase letters, digits, `-` and `_`.
  A name that a built-in uses (including aliases and one-letter model
  shortcuts) is rejected rather than overriding it.
- **Frontmatter** is optional. `description` shows in `/help` and the `/`
  popup (default: the first body line); `argument-hint` shows next to the name.
  `allowed-tools` and `model` are recognized and rejected: bonsai cannot scope
  tools or the model to a single prompt.
- **Arguments.** Every `$ARGUMENTS` is replaced by the text after the command
  name. A body without the placeholder gets the arguments appended as an
  `Arguments:` paragraph. A body is sent as written (no shell or file
  interpolation), and one that expands to another slash command is refused.
- **Trust.** Project commands are inert until the workspace is trusted, like
  project skills and hooks; global commands always load.
- **Surfaces.** In the TUI they lead the `/help` board (marked `(custom)`, followed
  by any skipped files and the reason) and follow the everyday commands in the `/`
  popup; files are re-read on every slash submit, so edits apply without a restart.
  A custom command runs only while the agent is idle. `bonsai -p "/review-pr 42"`
  runs one headless, and [ACP](acp.md) editors receive them as
  `available_commands_update`.

## Appearance

| Command | Arguments | Does | Headless |
| --- | --- | --- | --- |
| `/theme` | `[<name> \| auto \| light <name> \| dark <name> \| export <name>]` | theme picker / switch / match the terminal / export ([Theming](theming.md)) | no |
| `/bonsai` | — | regrow the decorative tree | no |

## Behavior while the agent is running

Invoking a command mid-run classifies it: read-only reports (`/ctx`,
`/tasks`, …) run immediately; lock-free actions (`/update`, `/theme`,
posture toggles) apply immediately; model switches defer until idle; state
changes (`/clear`, `/compact`, `/commit`, `/review`, provider mutations)
open a **busy-command** modal offering queue / open read-only / cancel run /
dismiss. Plain text typed mid-run queues as the next user message
(withdrawable with `Up` on an empty composer).

Built-in command names match case-insensitively; custom command names are
lowercase. `/subtasks` is the one legacy alias.
The single-source registry for all of this is
`src/commands/metadata.rs`; shared TUI/headless handlers live in
`src/commands/handlers/common.rs`.
