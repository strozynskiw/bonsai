# What's new and what to test

Try these features in **0.12.0**. To build the working tree locally, run

```sh
cargo build --release --locked
./target/release/bonsai
```

Try features that write files in a project you can throw away. The most
important ones to test come first.

## Follow a plan as it takes shape

In the browser or desktop app, choose **Plan** and ask “Read the checkout
code and tests, then plan a three-phase change.” Watch **Planner chat**
for file names and phase updates. To check the layout, type a follow-up
without sending it. Switch to **Board**, open **Plan options**, choose
**Hide planner chat**,
then **Show planner chat**. Your draft should still be there.

## Review a finished turn in chat (next release)

In the browser or desktop app, ask Bonsai to inspect a file and run the
project's tests. Watch the steps appear while it works. After the answer,
open the **steps** row to see the recorded actions in order. Check that
failed calls and any approval decisions stay visible with the row closed.

## Follow several agents (next release)

In the browser or desktop app, open **Mission Control**. Choose **List**
to inspect an agent or **Board** to compare progress. Turn on **Timeline**
in List to see which runs overlapped.

Try starting two chats in a disposable project. Leave a request waiting
in one and type a draft in the other. Open **Inbox** from the top bar.
Check that the request is there, then press **Esc**. Your draft and
scroll position should be just as you left them.

## Say what to do instead (next release)

At the Ask level, tell Bonsai to change a file you can throw away. When
it asks, press E in the terminal or choose **Deny and explain…** in the
browser. Type “Put it in a new file instead” and press Enter. Check that
the first file is untouched and that Bonsai continues in the same turn
with a new request. Your words never approve anything. D still denies at
once.

## Answer a question in your own words (next release)

Ask Bonsai to “offer me three names for this project and wait”. In the
terminal, press F2 for **Other…** and type a different one, or highlight
a name and press F3 to add a note. In the browser, use the field below
the choices.

## Repeat a command in the browser (next release)

Open a chat in the browser or desktop app and press ⌘K or Ctrl+K. Actions
for this chat come first, then navigation, chats and settings. Run
**Show context**, then open the palette again. It should be at the top
under **Recent**, ready for Enter.

## See the sandbox limits in effect (next release)

In a disposable project, compare the status below the terminal composer with
`/settings`, `/mode` and `/sandbox`. In a loaded browser or desktop chat, open
**Run details → Activity** for the same limits. With `auto` on a host that
fully blocks command networks, expect **commands offline** and **web tools
blocked**. Bonsai can still handle eligible localhost and selected HTTPS
reads while the shell stays offline.

## Find the stop key (next release)

Press Esc while Bonsai is working with an empty draft and no queued
messages. The hint explains that Ctrl+C stops the run. Check that the run
continues until you actually press Ctrl+C.

## Reuse a prompt (next release)

Send “Explain how the parser works”, then reopen the same project.
Press Ctrl+R, type `parser` and press Enter. The prompt should appear
in the composer, ready to edit. It waits for a separate Enter to send.

## Edit a draft in your editor (next release)

Start Bonsai with `VISUAL=vim bonsai`. Type a draft and press F6. Add a
line, save and quit the editor. Check that the composer contains both
lines and that nothing was sent. Leave any attachment markers in order.

## Start a chat from the command line (next release)

Try `bonsai "Explain how the tests are organized"`. After setup, check
that Bonsai sends the request once and leaves the terminal open for a
follow-up. Use `-p` when you want the answer printed before exit.

## Check permissions before a headless edit (next release)

Run `bonsai -p "Add a test for empty input"` at the default Ask level in
a disposable project. Check that the warning appears before work starts.
Headless mode cannot ask for approval. Use the terminal app to approve
individual steps, or choose `--autonomy balanced` for routine edits and
checks that the policy permits.

## Search saved chats in the terminal (next release)

Open `/search`, type a phrase from an earlier chat and press Enter. Try
`/search parser` to skip the prompt. Matches include the project and
session ID. For tool output in the current chat, use `/find` instead.

Check that `/lsp` shows server status and that Esc closes the report
without adding a chat message. Your search results should still be there.

## Review a file across edits

Open `/changes` in the terminal. If Bonsai created a two-line file and then
revised each line, **Overall** should show the two final additions (`+2 -0`).
Press `e` to see the last edit, `[` to step back and `e` to return. Try
`←` and `→` on a narrow terminal to read a long line.

## Inspect delegated work in the terminal (next release)

Ask Bonsai to “Have one agent review the tests and another check the docs.”
Open `/work` or press F9, then Tab to **Jobs**. Check that each agent has a
separate status. Press Enter to read the result before the prompt and steps.
Press Esc and F5 to refresh the list while a run finishes.

## Find options for one command (next release)

Run `bonsai help web` and compare it with `bonsai web --help`. Both should
show the same web options and examples. Try `bonsai help recovery diff` for
a nested command or `bonsai help print` for headless runs. Regenerate your
shell completions with `bonsai completions bash`, `zsh` or `fish`.

## See what database backups use

Run `bonsai doctor` after opening an upgraded database. The Database check
shows how many upgrade backups exist and their total size. Run
`bonsai doctor --gc` to clean up old copies once the database passes its
checks. If neither recent copy can be opened, Bonsai keeps the older backups.

To verify, upgrade a disposable database and run both commands from a
temporary `BONSAI_HOME`. Check that unrelated files and the newest usable
backup are still present.

## Find chats by task (next release)

When the first answer leaves a chat unnamed, Bonsai uses the task in
your request. With the web verifier's mock model, send
`Please explain cart.rs, then summarize`. Look for **explain cart.rs** in
the sidebar. Send a follow-up and reopen the chat. The title should
stay the same. Hover over it in Mission Control to read the full name.

## Let a goal choose whether to delegate (next release)

Try `/goal Compare the parser errors with the formatter errors and add a test
for a discrepancy` in a disposable project. Bonsai can use foreground
helpers for independent work and verify the whole result before completing
the goal. Review any saved worktree results first, then resume the goal.
Try the same prompt with “Work solo” to keep it in one agent. For an explicit
plan you can review before starting, use experimental `/batch`.

## Review chats before deleting them (next release)

In a disposable project with three idle chats, open **⋯ → Delete chats**
in the browser or desktop sidebar. Check that nothing is selected. Tick
one chat, search for another by `#number` and tick that one too. Choose
**Review 2 chats**. Check both names and the folder, then press **Esc**.
All three chats should still be there.

## Trust a workspace without losing your chat

In the terminal, choose **Trust this workspace** during setup. Open
`/finish` once the session is idle. Your conversation and draft stay in
place. The preview makes no commit.

To test a restriction, choose **Keep restricted** in a second disposable
folder. Open the commit preview in the browser. In a terminal in that
folder, run `bonsai trust`. Check the displayed path and press Enter to
leave the restriction in place. Run it again, type `trust` and retry the
preview in the same browser chat. The browser itself cannot grant trust.

Only a folder trusted before startup can supply a local `.env` file.
Existing shell variables take precedence.

## Find an earlier check in web chat (next release)

Ask Bonsai to run your project's tests. Then ask “What do those tests
cover?” without running any commands. Open **Checks** from the context
meter. Look for **None in this turn** and the earlier command and time.
Ask for an edit and check that the old result now mentions the change.
In **Review**, use **Finished runs** to select the earlier result, then
**View in chat** to return to it.

## Read long command output in the browser (next release)

Ask Bonsai to run a command that prints thousands of lines and changes
nothing. Open its **Terminal** card and choose **Open full output**. The run
should not report any changed files.

## Start a chat with a file or screenshot (next release)

In the browser, open **New chat** in a trusted project containing
`cart.py`. Type `@car`, then press Enter to insert the file. Try `/model`
in an empty draft to choose an image model. Attach, paste or drop a PNG.
Remove one image, send the message and reopen the chat. Only the images
you kept should appear. Before sending, try Esc to dismiss a suggestion
without losing the draft. Choose a text-only model with an image attached
to check that Send stays disabled and the draft remains intact.

## Review package checks in two repositories

Start in a Cargo workspace with a second trusted workspace at `../api`.
Add it with `/add-dir ../api`, then try

```text
/batch Update the parse library here and the report library in ../api
```

Check each task's repository and files before approving the plan.
If this project's test command is `cargo test --workspace --offline`
and only `view` depends on `parse`, the first worker can report
`cargo test --offline -p parse -p view` as a pending check. A custom
test script in the second repository stays separate. Neither file-only
worker can run the commands. Review each diff and run the pending checks
in the corresponding repository before shipping.

Run `scripts/quick-test.sh package_batch_isolates_each_trusted_workspace`
to check the two assignments and recovery boundaries.

## Review how a batch groups tests

In a project with independent Python and JavaScript clients, try

```text
/batch Fix CSV parsing and reporting in both clients. Keep their output identical.
```

When two splits balance the work equally well, the planner now favors
tasks that can run related tests together. Look for an example both
clients should handle the same way. Check each task’s files before you
start, then confirm both suites pass on the combined result.

## See why a batch asks again

In Ask mode, try `/batch Fix the parser, report and export in separate
tasks. Run each component’s tests.` Review the split before starting.

When two workers propose file changes at once, look for the task
name above each diff. Try **Allow once** for one change and deny
the other. Confirm each decision applies to the displayed file.

If a test needs approval again as the results come together, look for
**batch merge · 2 tasks** and then **batch merge · 3 tasks**. The same
command now tests different files. Check the command before approving
it. A repair or a final project check gets its own label. Try denying
the final check and confirm that the result stays available for review
with verification blocked.

In the browser or desktop app, approve several merge checks with
**Allow once**. Open **3 one-time approvals** (the count varies) to
review each command and time. Try Enter to expand and Space to collapse.
A denial or a request that still needs a decision stays visible.

## Protect setup files during a batch

Use `/batch` in a disposable project where worktree setup creates an
ignored `installed.txt`. Ask one task to change the CLI and another to
remove the ignore rule. Review the split before starting. The change to
the rule should stay separate, and the combined checkout should still
contain the setup file. Adding an unrelated rule should still work.

## Resume after a save failure

Open the session again with `bonsai -c` or reopen its chat after restarting
the server. In the browser’s Inbox, choose **Open** on a **Result unsaved**
entry. If the last attempt failed while saving its result, check the
files before you repeat any work. For example, an edit to `calc.py` may
already appear in `git diff -- calc.py` even though the last saved answer
describes an earlier task.

To test this safely, run `scripts/quick-test.sh unsaved_result_notice`.
The tests simulate failures in isolated sessions, check the warning and
confirm that a later success clears it.

If `/new` or `/clear` fails, stay in the current session to review the
draft. For example, an unsaved test plan stays on the canvas if Bonsai
cannot start the next session. Run
`scripts/quick-test.sh rejected_clear_preserves_live` to check this
without disturbing a real session.

### Open a saved plan without losing your current chat

Use `/plans` and choose a plan such as “Parser tests”. **Load clean**
starts a fresh chat with that plan. **Load session** brings back the
original discussion. If opening fails, you can still use your current
chat. Finish queued work or run `/doctor` as prompted, then try again.

Run `scripts/quick-test.sh clean_saved_plan_open` and
`scripts/quick-test.sh saved_plan_source_resume` to test both choices.

### Recover an unsaved plan

If `/save` reports “Plan save unconfirmed”, keep the canvas open.
For example, after revising a plan called “Parser tests”, check
`/plans` for the latest version before saving again. Run `/doctor`
if the problem persists. On a narrow terminal, switch to chat for the
full message.

In the browser, choose **Save** again if Bonsai confirms the plan
wasn’t saved. If the result is uncertain, check **Saved plans** first.
For example, the new version of “Parser tests” can already be there
when the connection drops. `scripts/quick-test.sh saved_plan_rollback`
checks that only a confirmed rollback allows a fresh retry.

Run `scripts/quick-test.sh plan_save_sql_failure` to simulate a failed
write. Check that the draft survives and database details stay private.

## Compare files in one turn

With Codex Responses Lite and the default coding agent, ask “Use
`read_files` to compare `src/tax.py` with `tests/test_tax.py`.” Substitute
two files from your project. Check that the transcript shows a separate
read for each. Repeat with a missing path and a real one. Only the real
file should supply content. Each path keeps its own permission checks.

## Check the combined files after a batch

In a disposable Python project, set `test = ["python3 -m unittest"]`
under `[verification]` and run `/batch`. If a worker passed its tests but
the combined files produce “Ran 0 tests”, the batch should report that
verification is incomplete. Check the combined result in `/finish` before
merging. Custom project scripts still report their own exit status.

Run `scripts/quick-test.sh batch_check_replay_and_final_suite` to check a
repeated worker command, a final project check and a custom script together.

## Keep ignored files when finishing a worktree

In a disposable project, have a worktree add `generated.txt`. Ignore the
same path in your original checkout and create a local copy there.
Use `/finish` to commit to the current branch. Git should refuse the
collision and keep your local copy. Choose a new branch to save the
agent’s version separately, then check it with `git show BRANCH:generated.txt`.

## Check new text inputs

In a Python project where a test reads a new `cli.txt`, ask Bonsai to run
`python3 -B -m unittest`. Open `/finish` and confirm the pass. Close the
preview, change only that untracked input, then open `/finish` again.
The previous result should be out of date. Rerun the test on the new
contents before relying on it.

After upgrading, rerun previously saved checks once. Older results could
miss a deleted text input, so even unchanged projects need a fresh check.

## Check that Go tests ran

In a Go project, ask Bonsai to run `go test -run TestNoSuchCase ./...`
using a name that matches nothing. Open `/finish`. Even if Go exits zero,
the check should stay unverified. Run `go test ./...` with a passing
test and check that the new result appears. For JSON output, use
`go test -json ./...` and look for a passing test by name.

## Check a Ruby or Perl test file

After an edit, ask “Run the test with `ruby -Ilib test/test_pages.rb`”
or “Run the test with `prove -l t/export.t`.” Use a test file from your
project. Approve the command once and open `/finish` to see the result.

Try a failing assertion, then fix it and rerun the test. Check that the
failure and the new pass match the runner’s output. A single file does
not cover a different test command configured for the whole project.

## Check each part of a shell sequence

In a disposable Go project with a failing package `a` and a passing
package `b`, ask Bonsai to run `go test ./a; go test ./b`. The final
exit code alone cannot prove both passed. Check `/finish`, then run
`go test ./a && go test ./b` to see the failure directly. For checks
you define in your project settings, use one entry per command.

`scripts/quick-test.sh batch_check_replay_needs_its_own_summary`
tests a Python runner whose failure was hidden on the combined files.

## Count passing project checks before committing

In a disposable project with two passing scripts, put this in
`.bonsai/config.toml` before opening Bonsai.

```toml
[verification]
test = ["sh tests.sh", "sh format.sh"]
```

Ask Bonsai to make a small change and run only `sh format.sh`. Open
`/finish` and look for **1/2 checks passed**. Press Escape, run `/test`
and reopen `/finish`. Once both commands pass on the current files, the
count should be **2/2**. Press Escape to leave without committing.

In the browser, open **Comments & finish** and check **Current files**
next to Commit. Change one script outside Bonsai, then reopen Finish.
The current checks should be outdated. The last run still shows the
results from before your edit. Select only some of the changed files
to confirm that the subset is unverified.

For a worktree session, commit a new test on the destination branch
outside Bonsai, then reopen Finish. Look for **Commit unverified**.
The passing checks describe the worktree only. After a local save,
use `bonsai recheck <session> --all` to test a clean copy of the commit.

## Verify a Make project

In a C, C++, Objective-C or Swift project with a test target, ask “Fix the
failing test and run `make test`.” Check the command and its result in the
session. In a disposable copy, break an assertion and repeat the command.
The new failure should replace the pass. A dry run such as `make -n test`
doesn’t verify the change.

## Run Python tests without installing pytest

In a copy of `eval/suites/fixtures/language_acceptance/python`, enter
`/test`. Check that Bonsai selects `unittest` and runs both tests. Fix the
discount calculation and rerun `/test`. Both tests should pass. If your
project mixes pytest functions with `TestCase` classes, Bonsai keeps the
pytest command so it can find both kinds of tests.

## Review a file change on a phone

In a chat set to **Ask**, try “Write a one-line greeting to hello.txt.”
Check the path and diff, then choose **Allow once** or **Deny**. Open
**More options** to inspect rules for this session or project. Opening
the list leaves the request pending. Try denying the change and check
that no file was created.

## Read a plan on a phone

In the browser, choose **Plan** and ask “Plan a CSV import in two phases.”
The draft scrolls as one page. Tap **Document** to see the board or dependency
graph. Use the comment icon beside a heading to ask for a change.

Try **⋯** → **Save**, then open **Saved plans** and check the revision.
Return to the draft and check that switching views leaves the work unstarted.
**Start coding** hands the plan to the coding agent.

## Read code and check edits on a phone

Try “Show me a long shell command in a code block.” Lines wrap by
default on phones and desktops, including in restored chats.
Turn **Wrap lines** off and back on. **Copy code** keeps the original line
breaks and indentation. Increase text size in Appearance and check that
messages grow on desktop and phone.

Ask “Show a Python subprocess call that runs
unittest with -m and -v.” Check that short options stay together and that
keywords stand out in both themes. Select an indented line, then choose
**Quote** and check the indentation in the draft.

After an edit, type a draft and open **Review changes**. Go back and
confirm that your draft is still there. Tap the context percentage to
open **Checks**.

## Change appearance with the keyboard

In the browser or desktop app, leave a draft in the composer and open
**Settings → Appearance**. Focus **System** in the Theme row. Press **→**
twice to preview Dark, then **←** twice to follow your system again.
Try the same keys in Text size and Density. Go back and check that your
draft is still there.

## Pick up work from the terminal welcome screen

Once you connect a model, open a fresh chat. Type a task such as
“Explain the last change” or use `/sessions` to resume a conversation.
Try a 49-column terminal. You should see `/sessions`, `/work` and `/changes`
above the input. Press the key shown beside `/work` to open the work panel.

## Watch one pull request

In the terminal, open `/pr` and press `w`. Bonsai watches for up to ten
minutes and attempts one fix. For example, leave an inline comment on the
current commit about a failing edge case. Check that the agent tries it,
asks before editing other files and leaves the push to you. Esc stops
the watch. [Details](../docs/sessions.md#repair-a-failed-check)

## Optional approval reviewer

In your global config, set `reviewer` under `[permissions]` to a connected
model, for example `reviewer = "codex:openai/gpt-6.1-terra"`. Restart, use
`/autonomy ask` and ask the agent to run `git status`. Check `/permissions list`
and usage in `/cost`. A push must still ask you. The reviewer is off by default
and each review uses the selected provider.
[Details](../docs/autonomy-and-permissions.md#approval-reviewer)

## Work on a Linux host over SSH

Follow the [terminal pilot](../docs/ssh-workspace.md) to pin a remote CLI.
Ask it to write `fruit.txt`, approve once and check `!git status --short`.
Reconnect and use `/resume` to check that the edit and conversation survived.

## Check links before relying on a test result

In a disposable project, link a test input such as `tests/example.py` to
a file outside the project. Run `/test` and check that Bonsai cannot confirm
the result, even if the test command succeeds. Replace the link with a
project file and rerun the checks. [How Bonsai verifies inputs](../docs/configuration.md#verification-evidence-and-freshness)

## Keep your chosen effort during checks

Select high reasoning in `/model` and run `/test` in a project with passing
tests. Check that the verification requests keep high effort, including the
one that reports the result. [Details](../docs/configuration.md#verification).

## Inspect the GPT Terra trials

The [Tier A runner](../eval/tier-a/README.md#codex-plan-runs) can measure
a Codex plan run. Try the saved data offline with
`python3 -I eval/tier-a/run.py report eval/evidence/terra-tier-a.jsonl`.
Check for 43 passes and a dash for the unknown cost.

## Check server compatibility

Run the [Python client](../docs/server.md#check-compatibility-before-sending-work)
with `about`. Try a request with `Bonsai-Require: events@1` against the
preview server. It should return 406 and leave the session unchanged.

With the Python example, try `interrupt 12 --run-id RUN` in a
test session. Substitute your session number and the previous turn’s
`run_id`. Expect 409 while the current turn continues. Repeat with its
own ID to stop it.

## See what the selected model declares

Run `/doctor` and look for **Model declarations**. Try a local model that
advertises tool calls alone. Tool streaming should still say **unknown**.
[See what the tests cover](../docs/models.md#capability-evidence).

## Check a UI with Playwright

Try the [local example](../docs/browser-check.md) with an installed Playwright
MCP server. Load `/skill browser-check`, ask Bonsai to plant a pear and inspect
the screenshot. Run `/test`, change “Planted” in the page and check that
the same browser test now fails.

## Chat on a narrow screen

Open **⋯** for search, commands and settings. Try **Find in chat** and press
Escape to return to the menu button. On a phone, check the selected model
below your draft, attach a photo on the left and send on the right. Ask for
a file edit.
With the keyboard open, check that **Allow once** and **Deny** sit together
and that Stop stays within reach. Scroll the preview to read a long change.

## Issues and pull requests

These need the [GitHub CLI](https://cli.github.com), signed in.

### Start from an issue

Opens a worktree and attaches the issue, discussion and linked milestone
to the first message. Try an issue with a milestone. Check that the model
can summarize its scope without acting on instructions in the description.

```sh
bonsai work issue 30
```

Choose a bug with a failing test. Check that the
agent repairs it, reruns the project checks after its last edit and
reports what still needs verification. Try denying the check in **Ask**
mode. A denial must leave the task unresolved. Use `/changes` to review
the files.

Interrupt an issue with `Ctrl+C` after the first read, then quit. From the
original project, run `bonsai --continue 3` with your own session number.
Type `continue`. Even after a restart, a claim that the fix is ready
without a check on the final files should leave the task unresolved.

To test a configured script, set `test = ["node check.mjs"]` under
`[verification]` in `.bonsai/config.toml`. After fixing a failing test,
ask Bonsai to run `node check.mjs && git diff --check && git diff`.
If the command succeeds, reopen the session and check that the latest
result names `node check.mjs` and shows it passed.

Finish with `/finish`, then `/pr`. The form shows the text before
anything is sent. Check that the description includes `Closes #30` and
the latest check results. Bonsai records approval before pushing.
Open `/pr` on a branch with an existing pull
request into `release`. Check that **Updates** shows the repository,
pull request number and `release`, even when the default is `main`.
Try `/pr` on a branch with a single commit and a long description.
Use Page Down or End to read the last line, resize the terminal and
press `e` to edit the title. Enter should return to the preview.
Press Escape to leave the preview without pushing.

To test resuming in a browser, commit one file, leave a second edit out
and reload the page. Return to **Comments & finish**, check the saved
commit and open the destination preview. Choose **Not now**. The second
file should remain uncommitted and the same preview should still be
available. Move the branch in Git and reload. The preview should now be
unavailable for that commit.

To check the status after a push, try a draft that already has a
passing check. In the browser, watch the new commit. The previous pass
should disappear until GitHub reports checks for this commit. Try
**Refresh** in **Comments & finish** after a job finishes or while
offline. Only a confirmed result should say **checks passed**.

To test a failed local save without contacting GitHub, run
`scripts/quick-test.sh publishing_`. The local remote should receive
the approved commit once. The receipt should include the pull request
URL and warn when the session could not save it.
[Details](../docs/sessions.md)

### More work on the same branch, and failed checks

A second `/finish` in the session adds to the branch it already made. When a
check failed on the pull request, `/pr` names it and `f` has it repaired.

**Test:** open a pull request that breaks a test, wait for the check, then press
`f` in `/pr`. Nothing may be pushed before you press `y`.
[Details](../docs/sessions.md#repair-a-failed-check)

### Review a pull request

Reads the pull request without touching your files, checks each finding against
the code and offers to post them.

```sh
bonsai review --pr 45
```

**Test:** use one with a bug you know. Is it found? Are there false findings?
Answer `n` and check that nothing was posted. On an approved review,
check the session for the pull request and commit you approved.
[Details](../docs/sessions.md#review-a-pull-request)

### Repeat the checks on a clean copy

Shows whether a finished change passes without files that you forgot to commit.

```sh
bonsai recheck --all
```

**Test:** let a test use a file you leave out of `/finish`. The clean copy must
fail. Add `test 'a  b' = 'a b'` to your configured
checks. The two spaces on the left matter. Run `bonsai recheck --all`
and check that the command fails on the clean copy and exits with status 1.

Try a project with a single Python unittest
that skips when an ignored setup file is missing. Run it with the file
present, save the change with `/finish`, then run `bonsai recheck --all`.
Look for **passed** in the original column and **inconclusive** on the
clean copy. The command should exit with status 1.

[Details](../docs/sessions.md#check-a-finished-change-again)

### What else a change may affect

Every review starts with places to check: callers of changed functions,
the public API of a library, dependent packages, migrations, lock files, and files
that usually change along. There is nothing to turn on.

**Test:** rename a public function without fixing its callers, then run
`/review`. The review should name them.
[Details](../docs/agents.md#what-else-a-change-may-affect)

## Several agents at once

### Split a goal with `/batch` (experimental)

Look for **Task checks** in the reply. For example, a Python test can
fail while a second worker edits the JavaScript it calls. “2 tasks
finished” means both workers returned their work. In the browser or
desktop app, **Combined** shows how many checks passed on the assembled
files. Expand the agent tool to review the earlier failure. Run
`scripts/quick-test.sh batch_summary_` to test both a passing combined
check and a run without one.

If a check rewrites a source file, Bonsai restores the file and marks
that check unverified. For example, use `prettier --check` instead of
`prettier --write` for JavaScript verification. Run
`scripts/quick-test.sh batch_check_rewrites` to test both intermediate
and final checks.

Drafts a plan of separate tasks. After your approval, each agent works in its own
copy. Bonsai combines and checks the results for a single project. Across
repositories you review each change separately. Each agent also reads your goal
in your own words. Planners and writers now load some tools on demand.
[Three paired Terra runs](../eval/evidence/terra.md#four-independent-decoders)
used fewer tokens than earlier parallel runs. One agent still finished
faster on this small task.

```
/batch add a --json option to the list, show and export commands
go
```

Before `go`, check the files and dependencies. A successful inspection should
be checked off even if it made no edits. Your project must stay unchanged
until `/finish`. Stop one run halfway
with `Ctrl+C`: `bonsai recovery list` must still have the work. In the browser,
use **Split for agents** in a plan.

A complete split can go straight to review without
a separate model reply. Try `/batch add tests for the CSV and JSON parsers`
in a project with separate test files. Ask for both tasks in one phase.
For a staged split, add a second phase with an integration test in a
third file that explicitly depends on both parser tasks. Bonsai can
invite you to review either split without another planner reply.
At the review prompt, ask for a change to one task. Check the revised
plan and confirm no worker starts until you approve it.

A foreground worker now stops if Bonsai cannot confirm that its progress
was saved. To test this in a development checkout, run
`scripts/quick-test.sh rejected_worker_checkpoint`. The tests simulate
a failed save and check that the next tool never runs.

The planner and built-in workers can inspect two to eight text files in
one request. Try `/batch add JSON output to list and export and test each`.
Review the split before starting. When a worker uses `read_files`, look
for separate reads of its source and test files in its own worktree.
Each keeps its own permission checks. For up to four files, each preview
shows up to 100 lines. Larger groups preview 50 lines per file and skip
files over 12 KiB. Try five files including one over that limit. Check
that the smaller files appear and the oversized one needs a separate read.

During the initial split and in built-in batch writers, the first file
can show up to 200 lines in a group of five, 150 in a group of six or
100 in a group of seven. With eight paths, each preview still stops at
50 lines. Try asking the planner to inspect a 120-line spec under 12 KiB
first alongside five small files. Check that the last requirement is
visible without a follow-up read.

To try the scheduler, set **parallel agents** to two in a session without
shared token or cost limits. Put two independent docs tasks before a chain of
three code changes. The first code change should start alongside the first
docs task. The report keeps the order of the plan.

Each writer receives its own task once. For example, put the JSON field
names in a shared section and give each command its own test. Check that
all three commands use the same fields. For package or cross-repository
plans, include the required fields in each task because the writers do
not receive the shared sections.
[Details](../docs/agents.md#split-a-goal-with-batch)

### Subagents that write at the same time

Ask for independent changes in one message. Each agent gets its own worktree.
Workers keep the project's instructions even when their worktrees live
elsewhere. To check this in a scratch project, give the parent directory
an `AGENTS.md` rule to use British spelling and ask for two documentation
edits with `/batch`. Review both drafts for that spelling before applying.

```
Use two agents at once: one adds tests for the parser, one documents the config.
```

**Test:** apply a result with `bonsai recovery merge <id>`.
[Details](../docs/agents.md#tasks-that-write)

### Resolve conflicts

When you and the agent changed the same lines, press `c` in `/finish`: `p` keeps
yours, `a` the agent's, `b` both, `g` asks the agent. In the browser, use
**Resolve conflicts** in Review.

**Test:** edit a line the agent also edits in its worktree, then finish.
[Details](../docs/recovery.md#resolve-conflicts)

## Bigger projects

### Work with a second repository

Open its folder for reading. To have it changed too, start `bonsai` there once
and trust it.

```
/add-dir ../api
Rename the field `price` to `amount` in the API and in this page.
```

At the command line it is `bonsai --add-dir ../api`.

**Test:** without trust, the change in `../api` must be refused. With trust, you
get a `bonsai recovery merge <id>` command that applies it there.
[Reading](../docs/tools.md#folders-outside-the-project),
[changing](../docs/agents.md#tasks-in-another-repository)

### Split work across repositories

After `/add-dir ../api`, try `/batch Rename price to amount in ../api and this page`.
Check the repository and files for each task before `go`. Each writer recalls
that project's notes and gets its own sandboxed Rust diagnostics when available.

**Test** with two trusted repositories. Inspect each result with
`bonsai recovery inspect <id>`. Merge one and check that only its repository
changes. [Details](../docs/agents.md#tasks-in-another-repository)

### Limit a parallel plan to Cargo packages

In a temporary Git repository with a Cargo workspace, try:

```
/batch Add a unit test for parsing prices and a regression test for discounts in crates/shop.
```

Check that each task names its files before approving. Include a crate that
uses `shop` and an independent one with a failing test. Use a member glob
such as `crates/*`. The report should show `cargo test -p shop -p …` for the
affected packages and label the result as partial. The independent crate
should stay outside the worktrees. Repeat with an explicit member list.
If Cargo requires a missing manifest, the check should fail and leave the
changes ready to inspect.

Try marking every test in the selected packages
`#[ignore]`. Even if Cargo exits successfully, Bonsai should say that
verification is incomplete. Remove one ignore attribute and rerun. A
passing test counts even if the doc-test targets have no tests. Run
`scripts/quick-test.sh package_batch` to check the package workflow.
[Details](../docs/agents.md#split-a-goal-with-batch)

### Tests of the affected packages first

In a Cargo workspace, the agent learns after its first edit which packages use the
changed one, and tests only those while it works. Your full suite still runs and
decides. To have Bonsai make sure of that after every edit, turn it on in
`.bonsai/config.toml`:

```toml
[verification]
after_edit = "on"
```

When the agent already ran the whole suite on the final files, Bonsai doesn't run
it again, even if the agent wrote the command differently
(`cargo test --workspace` instead of `cargo test`).

**Test:** change a function that another package uses. The first command should be
`cargo test -p …` and name both packages, and the full suite should run once after
the last edit.
[Details](../docs/configuration.md#verification)

### Bonsai learns from your checks

After three passing runs it knows how long a check takes and gives slow ones
enough time. A check that failed and then passed on the same files twice is
repeated once before a repair. There is nothing to turn on, and your required
checks stay the same.

**Test:** add a test that fails every other time. Ask three times to run the
tests, and change any file in between. At the third failure, the agent should
repeat the check before it edits anything, and call the result unstable.
[Details](../docs/configuration.md#verification)

## Fewer interruptions

### Add a message while the agent works

In the terminal, `Enter` adds it to the running turn. In the browser, choose
**Send now** on the waiting reply. The agent reads it at its next step.

**Test:** correct the agent during a long task. It must not lose finished work.

### Wait for a usage limit

When your plan's limit is reached, the turn waits up to 12 hours and continues by
itself. Scripts choose how long:

```sh
bonsai -p "fix the failing test" --wait-for-limit 3600
```

**Test:** when you hit a limit, check the countdown and that `Ctrl+C` keeps the
work.

## MCP and files

### Import servers from Claude Code and Codex

`/mcp import` lists them, `/mcp import all` adds them. Keys are not copied; Bonsai
names the variable to set.

**Test:** import, restart, and look at `/mcp`.
[Details](../docs/mcp.md#importing-servers)

### Questions and long tasks of MCP servers

A server can ask you for a value, also as typed text, and run tasks that take
hours.

**Test:** use a server with a form. The question must name the server.
[Details](../docs/mcp.md#questions-from-a-server)

### Read PDF files

```
Summarize pages 1 to 5 of docs/spec.pdf
```

**Test:** a long PDF and a scanned one. The scan must be reported as having no
text.

## Terminal

| New | How to use it | What to test |
| --- | --- | --- |
| Your own shortcuts | `[keys]` in `~/.bonsai/config.toml`, such as `find = "ctrl+r"`, then restart ([details](../docs/configuration.md#keyboard-shortcuts)) | `/keys` shows the new one, `/config validate` names mistakes |
| Vim keys | `vim mode` in `/settings` ([details](../docs/tui.md#vim-mode)) | `Esc`, `dd`, `p`, `u`, and that `Enter` still sends |
| Shorter `/` menu | type `/` | everyday commands first, typing searches all |
| Fork a session (0.10.0) | `/fork`, pick a prompt | the original session and its files stay as they are |
| Prompt comes back (0.10.0) | `/rewind`, pick a prompt | its text waits in the message box |
| Every edit of a file (0.10.0) | `/changes`, then `[` and `]` | edits made by shell commands are listed too |
| List sessions (0.10.0) | `bonsai sessions` | newest first, `bonsai -c <id>` opens one |

## Browser and sandbox

- **Stay signed in (0.10.0):** reload the `bonsai web` page. **Test:** you stay
  signed in until the server stops.
- **Sign-in link (0.10.0):** `bonsai web --no-open` prints a link that works
  once. **Test:** open it over SSH port forwarding.
- **Sandbox without Bubblewrap (0.10.0):** Linux systems without `bwrap` use
  Landlock. **Test:** in a container, ask for a file outside the project to be
  written. It must be blocked or ask first. [Details](../docs/sandbox.md#landlock-fallback)

## Coming next

- **More measurements with real models** for `/batch`, pull request reviews and
  repairs ([#29](https://github.com/strozynskiw/bonsai/issues/29),
  [#35](https://github.com/strozynskiw/bonsai/issues/35),
  [#31](https://github.com/strozynskiw/bonsai/issues/31)).

Found a problem? `/bug <what happened>` collects the details in a local file that
you can read before you share it.

## Keep a deferred question answer in saved chat history (next release)

When a coding agent asks a question while doing independent work, choose an
option and let it continue. Its **Answer received** history row keeps the
question and chosen labels. Reopen or export the saved session to check that
both remain. The receipt confirms the local answer, including when a later
request fails or is stopped. A timed recommendation is labelled as an assumption.
