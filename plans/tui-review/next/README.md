# Bonsai TUI · Classic Bonsai and Code first

[Open Classic Bonsai](index.html#turn) · [Open Code first](index.html#diff) · [Explore Why this change?](index.html#why) · [Review book](output/pdf/bonsai-tui-review.pdf) · [Current TUI guide](../../../docs/tui.md)

**Classic Bonsai is the default. Code first is where you go to read a patch.** From the conversation you can see which branch you are on, how much context is left, what changed and which test needs another run. Open the edit for the full diff, its author’s explanation and the evidence. Return to the same draft and reading position. Both views share one session, one permission policy and one history.

The first three phases change the main workflow. The last two carry it through live jobs, accessibility and performance. A developer should leave a review able to explain a change, identify an assumption and name the next useful test.

This proposal uses [`170a29a8`](https://github.com/strozynskiw/bonsai/commit/170a29a8b3dd039df6a3899a921158ab90a40a69) as its baseline. The gallery updates all 56 previous scenarios and adds 14. It contains **70 proposed screens** with synthetic data, including one undersized decision. Switch widths to compare the same state. **Show related capture** opens one of 23 distinct terminal captures from the merged code, recorded with an isolated provider. Their content and dimensions can differ. The book pairs wide and compact layouts. The new controls, agent notes and timing targets are proposals. These files never run code against a project or contact a model.

## Three routes to try

1. **Understand a line of code.** [Classic](index.html#turn) → [Code first](index.html#diff) → [Why this change?](index.html#why) → [check the sources](index.html#sources) → [patch](index.html#diff) → [return to your draft](index.html#return). Compare the [split diff](index.html#split) at 104 and 80 columns. Look for what would break if you used `trim()`.
2. **Investigate a failure.** [Expand activity](index.html#group) → [find “tab case”](index.html#find) → [reveal line 18](index.html#hit) → [inspect output](index.html#output) → [latest](index.html#latest). For the configured check, follow [Work](index.html#work) → [files](index.html#files) → [patch](index.html#diff) → [file picker](index.html#tree) → [failing assertion](index.html#test-hunk) → [runner output](index.html#failed).
3. **Decide what you can trust.** [No saved reason](index.html#unrecorded) → [preview a question](index.html#ask-why) → [example after an explicit send](index.html#interpretation). Compare a [saved note after another local edit](index.html#old-why) with [stale tests](index.html#stale) and [one scoped rerun](index.html#compared). Inspect the [approval](index.html#permission), [project rule](index.html#rule) and [obscured decision](index.html#tiny) separately.

### How to read the example

The `grove` project on `fix/parser-tabs` is fictional. Its parser should trim spaces and tabs at both ends while preserving interior tabs and nonbreaking spaces. The examples branch at explicit decisions.

| Point in the example | What is known |
| --- | --- |
| Turn 7 | One edit was denied. A separate accepted edit changed one line. A shell script exited 3 and a different command timed out. |
| Turn 8 · A at 14:02 | Four files so far, +17 −5. Format and lint passed. Of 18 parser tests, 17 passed. The leading-tab assertion failed at `tests/parser.rs:42`. |
| Turn 9 · B at 14:11 | Edit 19 added six lines and removed two across two hunks. The first changed one line at `src/parser.rs:18`. The file now totals +7 −3 across edits and the session +23 −7. The result on A is historical. |
| Optional rerun at 14:14 | All 18 parser tests passed on B. Format, lint and the full suite have no current result on B. |
| Optional local edit at 14:18 | The workspace now contains `trim_start()`. The saved explanation for edit 19 still belongs to the old code. The current author and intent are unknown. |

A and B stand for recorded workspace identities. The interrupted recovery, approval, absent draft, queue, worker and binary examples are alternative situations. A link may switch between examples. No click in the gallery acts on a real session.

## Delivery sequence

| Phase | Change a developer should notice | Depends on | Release decision |
| --- | --- | --- | --- |
| [1. Classic Bonsai](index.html#turn) | See the branch, draft, activity and cost. Find the first failing line. | Stable anchors and event identities | Start with Classic and the existing accessible presentation. Use recorded facts only. |
| [2. Code first](index.html#diff) | Inspect a hunk and get back to the exact draft | Phase 1 navigation | Ship local browsing independently of agent support. |
| [3. Evidence and recovery](index.html#why) | Distinguish the reason for a change, expected behavior and a verified result | Phase 2 links, verification records, policy decisions | Release readable evidence, optional agent notes and recovery separately. Reruns come last. |
| [4. Live work](index.html#queue) | Correct queued input, follow output and identify who made an edit | Stable IDs, deadlines and bounded output | Inspect first. Queue changes require race tests. |
| [5. Personalization](index.html#display) | Tailor presentation and keys without changing what the agent can do | Action descriptions and profiling | Measure from day one. Ship preferences and measured optimizations separately. |

**First mergeable slice.** Render one real turn in Classic. Open a retained edit using the existing diff detail, resize to 64 × 16, inspect an earlier failed command and return to the exact draft, cursor, scroll position and selected line. Prove that a permission interruption and repeated Esc cannot submit input. Keep the existing renderer available while validating the new arrangement. Then add local Find and the complete Code first view. Use “No saved explanation” until the source exists.

### Visual direction

- **Keep the familiar color.** On Forest charcoal use leaf green for Bonsai, focus and success, sky blue for paths and shortcuts, lilac for the branch, amber for uncertainty and coral for failure. Tint changed lines and retain `+` and `−`. Use readable neutral text for prose, quieter dividers and one selection marker. Equivalent labels must survive 16-color and monochrome terminals.
- **Keep orientation stable.** Use the top row for project, branch, session and context. Put the measured or estimated used fraction beside the token counts. Put cost at the edge when priced. Keep the actual agent, model, approval and sandbox boundary in the footer. The review label describes a view. Entering it never selects another agent. Session progress means completed tasks, files touched and checks that still apply.
- **Give space back to the code.** Reuse [Bonsai’s original procedural tree](../../../src/tui/widgets/bonsai.rs), including the exact canopy, bark, pot palette, growth and `[ /bonsai ]` hint. The gallery freezes a fully grown frame from that renderer for comparison. The decorative bonsai has one place on an empty, sufficiently wide [welcome screen](index.html#welcome). Follow the existing [sidebar visibility rule](../../../src/tui/widgets/sidebar.rs). Any work, pending question, live data or review wins immediately. After the first message, an empty sidebar collapses and a [quiet conversation](index.html#idle) gets the width. Never reserve blank columns for the tree or animate it behind a dialog.
- **Let the user control depth.** A compact tool row opens the recorded output. One selected edit can carry a two-line reason. Code first gives that reason more room. Split diff and focused output temporarily take over both columns. Logs, approvals, forms and settings keep their own focus and reading order.

### Shared interaction contract

- Only one surface owns a key, paste, wheel event or click. Priority goes to a blocking decision, its read-only details if shown, the foreground view, active completion, then focused chat or composer. Opening a request must suspend the current surface, preserve its state and restore it only if the underlying session still exists. Consume the event that changes focus.
- Store the session ID, stable item or operation identity, source line and grapheme offset, screen row, selection, fold overrides, scroll and follow state on a bounded navigation stack. On return, resolve the identity first. If it disappeared, choose the nearest retained event, say what was lost and leave any pending action disarmed. Do not duplicate the live draft on the stack.
- Use one measured geometry for painting, cursor placement, mouse hit testing, selection and scrolling. In pickers, a single ASCII `>` identifies the selected row. Align secondary columns and preserve full text in details. Use words along with color. Keep copy ranges in source coordinates.
- At **104 × 26**, use the second pane for related evidence. At **80 × 24**, keep a single main list and show its selected details below when space permits. At **64 × 16**, give the active view full width and open details as a child. At **40 × 10**, reserve identity, effect and the actual decision keys first. Let content scroll. If any required action or scope is obscured, pause that action. Below 10 rows keep the draft, disable composer input and preserve the existing safe Back or Deny path. A [40 × 8 example](index.html#tiny) shows the lower boundary.
- Model a transition by its destination, target, request generation and effect. Never execute strings copied from a report, model answer, queue preview or search match. Keep current authorization and sandbox policy in the existing execution path. A requested action must be revalidated at dispatch. New UI fields are optional for older stored sessions.
- Keep output, drafts, private files and command arguments out of timing traces. Search only material the user can already inspect. Reuse secret handling for paste, copy, display and saved state. Do not introduce a durable index of raw tool output.

| Proposed entry | Behavior | Existing behavior to preserve |
| --- | --- | --- |
| `F7` or `/find` | Find in the current session or focused tool output | `Ctrl+F` moves the composer cursor. `/search` searches saved messages. |
| `F9` or `/work` | Inspect work without sending a turn | `F8` drafts a task or offers a separate preview. `/review` remains a separate review workflow. |
| `/changes`, an accepted edit or Enter on a file | Open Code first on the recorded patch | Keep `d` local to the existing transcript selection. In the composer it types a letter. In a decision the original deny key retains its meaning. |
| `/queue` | Inspect pending input while running | In chat, Enter queues, Esc steers the newest queued message, Ctrl+C stops the run tree. |
| `/questions`, `Alt+T`, `Alt+S` | Reopen pending questions, tasks and subagents | Existing entry points, deadlines and cancellation semantics |
| `F10` or `/actions` | Open the action palette | Slash completion and its current dispatch rules remain available. |

These are proposed defaults. Verify terminal delivery and command inventory collisions before reserving them. If a custom command already uses a proposed name, preserve access, explain the collision and offer an unambiguous alternative. Advertise the actual effective key in the footer and `/keys`. Keep printable navigation keys local to a non-editing view.

## Phase 1 · Classic Bonsai

**Default screen.** Keep the turn as the reading unit. Put the request and response on separate colored rails, fold successful exploration into a measured summary and show the selected edit inline. The diff shows its own hunk counts. The sidebar shows accepted totals across the session. A denied attempt gets its own visible outcome.

| Area | Wide · 104 × 26 | Middle · 80 × 24 | Compact · 64 × 16 |
| --- | --- | --- | --- |
| Identity | Project, session, branch, elapsed time when relevant, meter, used/limit, cost | Drop the bar and timer first | Keep branch and context used. Show cost when it fits. |
| Conversation | 64 columns for the turn and 40 for tasks, changes and checks when available | One column, with the selected detail below the turn | Short request, active change, response and one detail. Open the full item for long text. |
| Selected detail | Why this change? · Test output · Context | Same three choices | One excerpt, with full detail available on demand |
| Input | Full-width draft, distinct focus, effective shortcuts and runtime state | Keep the composer full width | Keep the actual input and safe controls visible. Pause if too small. |

**Branch and budget.** Resolve the checkout from the current working directory outside the render loop. Show the real ref, a short detached commit ID or an explicit unavailable state. Omit the ref outside a repository. Shorten in the middle on grapheme boundaries and offer the full ref and location in [repository details](index.html#branch). Skip a meter if the limit is unknown. Show `~` for estimates and the actual quantity in [Context](index.html#context). Session cost, token usage and the current model window have different scopes. Omit unsupported breakdowns, mark a partial price and never fill unknown values with zero.

**One detail at a time.** Tab moves focus out of the editor. Left and Right then switch between the selected edit’s note, the relevant test excerpt and the context view. Enter opens the source, output or context breakdown. Esc restores the caller. Mouse targets use the same action. When there is no associated edit or result, omit the unrelated detail. Prefer a current failure over an empty note. Never move a reader who has chosen a detail because an event streamed in. Until phase 3, expose the source and result with a plain missing-note state when needed.

Current [execution groups](../../../src/tui/app/execution_group.rs) already support expansion. The [saved-message search](../../../src/tui/run/commands/persistence.rs) prints up to 20 results. Add a separate, local search over the current retained transcript that can open the original location.

| Slice | Build | Accept when |
| --- | --- | --- |
| 1A · Anchors | Extend [reading anchors](../../../src/tui/widgets/transcript/layout.rs) and [selection](../../../src/tui/widgets/transcript/selection.rs) with a return point. Resolve by session, turn, invocation and original line, including duplicate tool IDs. | A click and Enter lead to the same output. Esc returns to the original row, draft and selection after a resize. |
| 1B · Find | Add local literal search over readable messages, tools and diffs. Case-fold with a map back to source offsets. Index incrementally by transcript revision. Reveal a folded match temporarily. | Navigate three results, narrow to zero, change scope, append a match and cancel. No provider request, permanent fold change, history entry or focus jump. |
| 1C · Turn layout | Derive compact runs of completed reads from [group semantics](../../../src/tui/widgets/transcript/group_semantics.rs). Carry timings only when measured. Keep approvals, denials, skipped work, interruption, edits, failed commands and timeouts visible or directly identified. | The refusal contributes no edit. Both failures are visible with one accepted edit. Expanding restores ordered tools and full copyable content. |
| 1D · Catch up | Share the same return behavior with the new-message indicator and Ctrl+End. Preserve the previous position once. Only tail-following readers advance with new output. | During a burst, the current result stays selected. A deliberate jump and return restores the same source span. |
| 1E · Identity and details | Use one snapshot for the top row, selected edit, context, footer and Work. Reuse theme roles and the existing runtime controls. Keep the tree exclusive to a wide, empty welcome. | Cross 103 ↔ 104 while context or a branch is changing. Verify a long Unicode branch, detached HEAD, unknown price, missing model window and an absent Git repository. The active input and scroll anchor survive. |

**Implementation boundaries.** Keep grouping and filtering in a derived view over [transcript records](../../../src/tui/transcript.rs). Do not alter the agent’s context, persisted message order, Serenity preference or the accessible linear transcript. Resolve snippets off the input path where needed. Cancel obsolete searches on session switch or rewind. A bounded search result window should disclose truncation and allow continued navigation.

**11 screens.** [Classic](index.html#turn) · [Test output](index.html#classic-test) · [Context](index.html#context) · [Branch](index.html#branch) · [Welcome](index.html#welcome) · [Group](index.html#group) · [Find](index.html#find) · [Reveal](index.html#hit) · [No matches](index.html#empty-find) · [Failure](index.html#output) · [Catch up](index.html#latest)

## Phase 2 · Code first

**A dedicated review mode.** Keep [Work](index.html#work) as Classic’s overview. Open [Code first](index.html#diff) to read code, including from the selected edit in chat, the file list, a matching check or `/changes`. Keep `/review` and its agent workflow separate. Opening, browsing and closing a patch are local, read-only actions with no provider call, tool invocation, prompt submission, change of autonomy or new session.

1. From chat, select an accepted edit and press `d` in the existing transcript context. The proposed `/changes` command opens the last inspected recorded hunk in this session or the most recent accepted change. If there are none, show [empty Work](index.html#no-work). From a specific link, honor the selected target first. Never substitute a newer hunk for a missing one.
2. Keep the path, recorded edit and hunk number beside the patch. At 104 columns use unified code on the left and **Why this change?** on the right, with predicted examples and the last relevant check. Use `v` for [aligned old and new lines](index.html#split). In a narrower terminal switch to unified and retain the selected side and line. At 80 columns put a short reason below the patch. At 64 columns `w` opens the full explanation separately. Use one column if either side lacks readable space. A requested split can return when space permits.
3. In the patch, `[` and `]` move by hunk, `f` filters files and `w` opens the note. In the note, `s` opens [sources](index.html#sources). Enter follows the selected reference. Missing sources explain why they cannot open. Remember each file’s position for this visit. A filter owns printable keys while editing. Active shortcuts always follow the foreground.
4. Esc backs out one level at a time. Restore the exact caller including selected file or transcript line, fold state, draft, cursor, selection, attachments, follow state and horizontal position. A visible draft preview in review is inert. Hide the preview before sacrificing code or decision keys. After a session change or rewind, discard stale destinations and pending actions.

The [sidebar](../../../src/tui/widgets/sidebar.rs) lists at most five changed paths and [mouse routing](../../../src/tui/mouse.rs) currently focuses the whole panel on click. Give every row an address and every summary a complete destination. Reuse the [diff detail](../../../src/tui/widgets/modal/detail.rs) and [input routing](../../../src/tui/keymap/mod.rs) where they already expose the right behavior.

| Slice | Build | Accept when |
| --- | --- | --- |
| 2A · Work | Connect task, file, check, background and queue sections to the same state as the sidebar. Omit empty sections. Preserve selected task ID and phase. Use Tab to move between populated sections. | Starting from chat, reach the sixth edited file and the failed check without scrolling chat. Empty Work offers no retry or destructive command. |
| 2B · Attribution | Expose two lists. **Bonsai edits** uses accepted recorded operations. **Workspace changes** reads current, unmodified Git state on demand, indicating staged, unstaged, untracked and unknown attribution. Compute outside drawing. | A second edit to the same file, a denied edit, a duplicate completion, an unrelated dirty file and a newer manual change give distinct, truthful rows. |
| 2C · Diff | Use [structured diffs](../../../src/diff.rs) for file tree, path filter, hunk jumps, unified and side-by-side previews. Restore each file’s last hunk. Default to unified when both sides cannot fit. | Match context lines across both views. The selected line survives a resize. Copy excludes signs, gutters and visual wraps. Binary, missing, renamed, deleted and shortened patches have explicit states. |
| 2D · Linked evidence | Resolve known source locations to the matching recorded patch, and an identified check back to its retained output. Route pending task suggestions through the existing F8 guard. | No ambiguous file or mismatched revision gets an automatic jump. A suggestion never replaces a draft, queues input or grants permission. |

**Counting rules.** A recorded operation is counted once even after replay. A path is counted once in the file list. Added and removed lines sum known accepted deltas, with partial coverage labeled. Reverting an earlier change can leave a zero net Git diff despite recorded edit activity. Show both facts. Exclude shell writes from direct Bonsai attribution without independent evidence. A failed Git read, unknown base or missing post-image gets a reason. Do not turn missing data into a clean status.

**14 screens.** [Work](index.html#work) · [Files](index.html#files) · [Local changes](index.html#outside) · [Code first](index.html#diff) · [Side by side](index.html#split) · [Explanation](index.html#why) · [Sources](index.html#sources) · [Back to Classic](index.html#return) · [File tree](index.html#tree) · [Long hunk](index.html#hunk) · [Test location](index.html#test-hunk) · [Binary](index.html#binary) · [F8 preview](index.html#draft) · [Empty](index.html#no-work)

## Phase 3 · Evidence and recovery

**Decision.** Make the evidence behind every consequential action readable first. Provide a focused handoff when returning to changed work. Keep ordinary successful turns short.

The current [verification records](../../../src/verification.rs) already represent workspace bindings and typed outcomes. [Completion reports](../../../src/completion_report/implementation.rs) contain delivery-time freshness. The current [TUI summary](../../../src/tui/widgets/sidebar.rs) hides the report when the transcript revision changes. These are three different questions. A message can change without any file changing. Files can change while the conversation is untouched.

### 3A. Derive a trustworthy result

Store or project a check’s resolved identity, scope, profile, working directory, attempt, start and result bindings, delivery binding and typed outcome. First reuse the existing records. Add optional persistence only for demonstrated gaps, with migration, old-snapshot, redaction and replay tests. Keep a check attempt separate from a raw tool result.

| Recorded situation | Display | Next safe action |
| --- | --- | --- |
| Passed or failed on matching inputs and a recent matching workspace comparison | Outcome, exact scope and comparison time | Inspect output or review a rerun |
| Input changed during the check or afterwards | Historical result, change indicator and reason | Compare inputs or review a scoped rerun |
| No binding, inaccessible working tree or unresolved comparison | Earlier outcome if known, current status unverified | Inspect the attempt |
| Policy blocked, explicitly skipped, cancelled or interrupted | The precise reason | Explain the blocker or recovery path |
| Different outcomes for attempts on the same inputs | Attempt history, unstable when marked by the verifier | Inspect the attempts before another request |
| A shell command exited successfully | Exit status only | Inspect command details |

Perform comparisons off the UI thread when opening Work, resuming, rewinding, receiving relevant changes and requesting a rerun. Set the current indicator to checking or unverified while the comparison is outstanding. Discard replies for an old session, check, scope or comparison generation. If change coverage is incomplete, display **Matched at 14:02**, never a continuously verified badge. Do not claim path-level freshness from a workspace-wide binding.

### 3B. Record why a specific change was made

A developer should be able to answer three questions separately. What changed in the code? Why did the author choose it? What have we actually checked? Only the first answer comes directly from a diff.

| What Bonsai has | What the developer sees | What the developer can do |
| --- | --- | --- |
| Accepted edit with a matching saved note | “Saved with edit 19” and author, trade-off, predicted behavior and remaining risk | Inspect the [note](index.html#why) and follow each [source](index.html#sources) |
| Diff with no matching note, including older sessions | “No explanation was recorded for this hunk” and a direct excerpt | Read the patch or [prepare a question](index.html#ask-why) |
| A later answer | “Interpretation after the edit” with the later turn and its input | Compare it with the original code. Keep the original note unchanged. |
| Current file differs or cannot be compared | Historical or unverified explanation with the recorded edit and comparison reason | Compare with current bytes or inspect the original patch |
| Refused, blocked, failed or merely proposed edit | Request and outcome only, with the proposed patch if retained | Inspect the decision. It contributes no applied change, no attribution and no check result. |

**Example saved with edit 19.** “The request allows spaces and tabs at the edges. `trim()` would also remove nonbreaking spaces. Limit trimming to those two characters.” Show `"\tAda "` → `"Ada"` and `"A\tB"` → `"A\tB"` as expected examples. Keep “No test on B yet” beside them. A separate risk prompts the reader to check U+00A0. The guard for an empty name is in hunk 2, outside this explanation’s scope.

**Deliver in two steps.**

1. **Local evidence first.** Read the accepted diff, saved request references and typed check attempts. Resolve only exact references to retained data the current user can inspect. Disclose missing or redacted sources. Never manufacture a reason from a nearby message, similar path, newer working tree or failed test. Use the same records for Classic, Code first and resume. This step works with existing providers.
2. **Optional agent extension.** Allow a capable agent to include a short user-facing change note in the same edit request. Start with one sentence about the intended effect and one sentence about the trade-off. Allow an optional risk, a bounded list of expected examples and references to existing request or check IDs. Keep this capability opt-in while measuring token cost, usefulness and compatibility. The display setting controls visibility only. Reading a note never starts generation. No hidden reasoning, private traces, full prompts or copied tool logs belong in a note.

**Record contract and ownership**

- The agent supplies explanatory text and optional source references. The runtime validates and owns identity, author, timestamps, accepted write outcome, actual patch and known post-edit file identity. The verifier alone supplies check status. An explanation is a claim by the author. It is never a permission reason, check, authorization token or executable command.
- Key the optional versioned record by session, actor or worker, turn, invocation or operation, affected path and exact recorded patch. Bind to a hunk only when the edit and hunk match unambiguously. Label a file-wide note as file-wide. If there is no reliable mapping, keep it at the operation or omit it. No matching by line number alone. Validate and bound references, size and display text. A rejected or malformed note cannot fail an otherwise valid edit.
- Capture at [tool execution](../../../src/tool/mod.rs) and [settlement](../../../src/agent/run_loop/settlement.rs) after the result is known. The existing [edit result](../../../src/protocol/mod.rs) carries a summary and diff. Keep the note optional, with a durable link to the accepted result. Avoid injecting stored notes back into model context on every turn. Project the same accepted operation through [tool activity](../../../src/tui/app/tool_activity.rs). Redact before saving, rendering, searching, copying or including a source in a draft.
- Persist the minimum fields with [snapshots](../../../src/tui/run/persistence/snapshot.rs) and [restore](../../../src/tui/run/persistence/restore.rs). Deduplicate replay. An interrupted or partial write needs a confirmed per-path result before attribution. A later edit invalidates applicability to that file without overwriting history. If the post-edit identity is unavailable, show the recorded note with “Current file unverified”. Rewind and session changes must invalidate unrelated lookups. A removed source stays unavailable.
- **Ask about this hunk** is optional. `q` prepares an explicit preview of the question and exact redacted excerpt. Show the destination session, current model, cost warning and existing session context. `i` can insert an editable draft only while the same target is valid and the composer is still empty. A draft or attachment opens the existing copy-only preview. Escape abandons the preview. Only a separate, deliberate submission from the visible composer asks the agent. A later answer stays attached to its own turn. Never enqueue, steer, rerun or write on preview.

**Acceptance.** Test an old session, duplicate tool IDs, two hunks with one note, a worker edit, failed and partial writes, missing sources, a forged check reference, replacement files, a later answer and a restored session. Assert zero provider requests for all inspection routes. A follow-up consumes exactly one explicit submission. An explanatory claim cannot make an earlier check current.

### 3C. Resume without replay

Build a read-only handoff from the [restoration path](../../../src/tui/run/persistence/restore.rs), the active goal, unresolved checklist, actual delivery history, recorded operations and a bounded workspace comparison. Show why the run stopped, the last confirmed action, relevant local changes, uncertain checks and any unsent material. If input is missing, name it. A disconnected process is historical. Keep an existing active session lease authoritative.

Return to chat on Esc. Use F3 only for recoverable undelivered content and F8 for suggestions. Preview separately when a draft exists. Require explicit goal resume, message submission and reattachment of any missing content. Link to the [existing rewind flow](../../../docs/sessions.md#rewind-a-prompt) where available and retain all current overlap, platform and active-work checks. No new automatic rollback.

### 3D. Explain scope before consent

Build a shared presentation from the actual [policy context](../../../src/tool/action_policy.rs), [interaction request](../../../src/interaction.rs), [prompt](../../../src/tui/widgets/modal/prompt.rs) and [keymap](../../../src/tui/keymap/mod.rs). Show the requested tool, target, verbatim arguments, effect, directory or destination, applicable duration, reason where known, exact Enter semantics and first edit. Give long targets an explicit continuation and full reading path. For a multi-target request identify the number and every target. Never generate example matches unless the matcher can prove them.

- A one-time refusal resolves only this request. A confirmed project denial can block future matches. Both paths show the correct source, scope and outcome.
- The second project step needs the full proposed rule and a fresh Y. Esc returns undecided. Read-only details, a request change, an obscured confirmation, paste or key repeat must leave persistent rules untouched.
- Test command-family reuse, exact commands, HTTPS, sandbox escape, hooks and MCP against their actual supported choices. Where the engine cannot explain a reason, say so. No broadened match or changed approval policy. Use [the balanced-mode qualification work](https://github.com/strozynskiw/bonsai/issues/153) for the permission cases.

### 3E. Rerun one trusted check

Start with read-only attempt comparison. Enable **Review rerun** only when Bonsai resolves a trusted local check with matching identity, directory and scope. Show the real command and environment boundary. Request execution through the [verification scheduler](../../../src/verification_scheduler/mod.rs), rechecking trust, target and inputs at dispatch. A change requires a new preview. Preserve normal permission prompts. Never execute imported evidence. Disable the action if the local scheduler cannot enforce that contract.

A retry adds an attempt. A green parser rerun leaves format and lint historical. Mark changes during an attempt as a reason the result cannot apply. A controlled clean-checkout review of a delivered revision belongs to [issue 257](https://github.com/strozynskiw/bonsai/issues/257). Keep that separate from this local-workspace action. Evaluate interruption handling against [issue 274](https://github.com/strozynskiw/bonsai/issues/274).

**20 screens.**

- Evidence · [Checks](index.html#checks) · [Failure](index.html#failed) · [Stale](index.html#stale) · [Unverified](index.html#unknown) · [Rerun](index.html#rerun) · [Untrusted](index.html#blocked) · [Comparison](index.html#compared)
- Notes · [No recorded reason](index.html#unrecorded) · [Preview a question](index.html#ask-why) · [Later interpretation](index.html#interpretation) · [Historical note](index.html#old-why)
- Handoff · [Resume](index.html#resume) · [Unsent message](index.html#restore)
- Decisions · [Edit](index.html#permission) · [Scope](index.html#scope) · [Command](index.html#command) · [Project allow](index.html#rule) · [Project deny](index.html#deny-rule) · [Too small](index.html#tiny) · [Declined once](index.html#refused)

## Phase 4 · Live work

**Decision.** Let people inspect and steer existing work. Keep execution and scheduling with the current runtime.

| Slice | Behavior and ownership | Race or failure to prove |
| --- | --- | --- |
| 4A · Questions | Reflect the authoritative [question deadline](../../../src/interaction.rs) in [composer status](../../../src/tui/widgets/input.rs) and the reopened question. Show the recommended answer separately from the cursor. Countdown only for timed goal questions. | Tab hides and `/questions` reopens without resetting. Race expiry against Enter. One resolution wins. A late key cannot answer another question. No approval has a timeout default. |
| 4B · Queue | Use [pending input IDs and full composer content](../../../src/tui/app/queue.rs). Start with inspection, then edit, reorder and withdraw. Compare session, item and version before mutation. Keep chips, mode and delivery kind. | Dispatch during editing preserves the revision for copy and delivers the original once. Never mutate a replacement row. The visible draft survives. |
| 4C · Output | Connect [task details](../../../src/tui/widgets/modal/tasks.rs) to retained, redacted output from supported [terminal sources](../../../src/terminal/implementation.rs). Bound memory per task and in total. Coalesce redraws. Show unsupported, trimmed and disconnected states. | Follow only while at the tail. Scrolling pauses the view, never the job. Expired selection cannot copy substitute text. Output inspection forwards no input and Esc never stops a task. |
| 4D · Agent tree | Extend [subagent details](../../../src/tui/widgets/modal/subtasks.rs). Follow recorded parentage, task links and dependency edges. Sum exclusive measured usage only once and distinguish the known subtotal from the overall total. | Children may end out of order. An absent parent produces a flat row. Missing price stays unknown. No runtime grant, new dependency or extra agent is implied. |

**When review is open.** Keep a running task or minimized question visible in the status area without stealing the selected patch or rewriting its note. A blocking decision suspends Code first and owns all input. Return to the recorded hunk if it still exists. Do not silently advance to a new edit. Read a worker’s [change note](index.html#agent-note) under its recorded author. The parent’s summary, the worker’s claim and the test runner’s result remain separate. A missing parent, duplicate operation number or late event cannot reassign authorship. Route an explanation draft through the same composer and delivery guards as any other message.

**Queue ordering needs a deliberate change.** The current `last_queued_input()` uses the last element. Once reordering exists, delivery order and creation order can diverge. Retain the newest eligible ID for steering and show the target in chat. Update the help text, key path, Up recall, steering logic, queued transcript placeholders and recovery tests together. Preserve the existing exclusion of incompatible deferred commands. If delivery has claimed an item, editing, moving and withdrawal stop immediately. Do not enable reorder until this is proven.

**Output boundaries.** Use current snapshots first. Introduce cursor-based streaming only after profiling identifies a real bottleneck, consistent with [issue 25](https://github.com/strozynskiw/bonsai/issues/25). Render text literally after stripping unsafe terminal control sequences. Redact before storage, display, search and copy. A retained-line number must come from the source. On restart do not reconnect a process by PID. No new multi-agent execution architecture is required.

**14 screens.**

- Questions · [Hidden](index.html#question) · [Answer](index.html#answer) · [Timed assumption](index.html#assumed)
- Queue · [Inspect](index.html#queue) · [Edit](index.html#edit-queue) · [Reorder](index.html#reorder) · [Withdraw](index.html#withdraw) · [Already sent](index.html#claimed)
- Live work · [Follow](index.html#live) · [Pause follow](index.html#paused) · [Eviction](index.html#gap) · [Agent tree](index.html#agents) · [Agent detail](index.html#agent) · [Worker note](index.html#agent-note)


## Phase 5 · Personalization

**Decision.** Make actions easier to discover, protect the keyboard habits people already have and remove measured redraw waste. Start the performance baseline with phase 1.

| Slice | Build | Accept when |
| --- | --- | --- |
| 5A · Actions | Index [command metadata](../../../src/commands/registry.rs), navigation, settings, model picker and session destinations locally. Classify each action as open, preview, insert or unavailable. Include reason and current shortcut. | Selecting a model opens its picker. A session gets an inspection step. A consequential command shows its effect and uses the existing decision path. Nothing executes from a fuzzy match. |
| 5B · Keyboard | Start with navigation overrides in trusted user settings only. Centralize [key resolution](../../../src/tui/keymap/mod.rs), context overlap, normalization and effective labels. Reserve confirm, deny, stop, send, exit and reset. | Reject Ctrl+F where it collides with editing. Check Tab aliases, unsupported chords, repeat and OS modifiers. Restore defaults after restart or bad config. A failed settings write preserves the previous map. |
| 5C · Readability | Extend [settings](../../../src/tui/widgets/modal/settings.rs) with previewable presentation options. Combine Forest and Paper with explicit text labels, reduced motion and a chronological mode. Preserve the current accessible path and existing Serenity state. | Theme cancel restores colors. No-color, low-color and keyboard-only runs distinguish exit, timeout, skipped and denied. Validate reading order with VoiceOver and a Linux screen reader. |
| 5D · Performance | Observe [event scheduling](../../../src/tui/run/event_loop/driver.rs) and [redraw intervals](../../../src/tui/run/event_loop.rs). Deduplicate identical title writes. Cache layout by stable content, width and style generation. Render visible rows, bound old wraps and coalesce output wakes. | Repeat the measurements below. Keep all input, approval, terminal title, deadline and persistence behaviors correct. Remove or disable changes that do not pay for their complexity. |

**Display defaults.** Launch in Classic. Open changes in Code first in the same session. Use compact routine activity, automatic diff layout, inline explanations when available and the welcome-only tree. In [Presentation](index.html#display), preview expanded activity, on-demand explanations, unified diff or a hidden tree. Never show a tree beside work, even with generous width. A theme preview must preserve the branch, context, selected hunk, pending approval and focus. Linear mode puts the edit, note, source and outcome in order, with equivalent keyboard access. Display choices never turn on agent note generation, send content or change approval scope.

**11 screens.** [Palette](index.html#palette) · [Consequential action](index.html#palette-safe) · [Bindings](index.html#bindings) · [Conflict](index.html#conflict) · [Save preview](index.html#binding-save) · [Appearance](index.html#appearance) · [Display preferences](index.html#display) · [Linear](index.html#linear) · [Quiet idle](index.html#idle) · [Trace targets](index.html#performance) · [Read under load](index.html#long-run)

### Performance experiment

The earlier local release comparison used 10,000 numbered records in one response, four warm-up cycles and 40 measured cycles per run, at 103 ↔ 104 columns by 26 rows. The order was reversed in the second pair. These historical numbers predate the proposed changes.

| Historical sample | Original release | Merged redesign |
| --- | ---: | ---: |
| Input to visible PTY echo, p95 | 0.50–0.52 ms | 0.44–0.54 ms |
| Resize to last observed output, p95 | 21.44–21.60 ms | 20.45–21.57 ms |
| Median output per resize | 9,626–9,683 bytes | 6,037 bytes |
| Peak resident memory, harness and children | 206–209 MiB | 206–210 MiB |
| Title updates in a 1.05 second idle sample | 18–19 | 18 |

These timings end at terminal output. Screen refresh and human response time are separate. The short idle sample suggests a place to investigate. Confirm which writes have identical values before treating them as waste.

1. Rebuild the merged control and candidate using the same locked release profile. Run five alternating pairs on the same host, backed by an isolated scripted provider. Keep geometry, fixture, key sequence and environment fixed. Report per-run p50, p95, output bytes, memory and missed events. Include raw sample counts and dispersion.
2. Repeat while receiving 10,000 output lines over ten seconds, with a folded failure, an active search and one question expiring. Include a second workload switching between Classic and Code first, changing hunks, opening sources and returning to the editor. Run a 30-minute session cycling widths, opening and closing tools, changing themes and switching sessions. Retain the same visible workload for each comparison. Test a stalled background producer separately.
3. Proposed release targets are no repeatable regression above 10% in median paired p95 echo, resize or peak RSS, zero lost input, correct deadlines and no duplicate unchanged titles in 60 settled idle seconds. For a failed timing target, reproduce in a second batch, isolate the expensive path and keep the old implementation if the cost persists. Investigate retained memory growth after caches warm. A smaller output stream alone does not demonstrate lower latency.
4. Save traces locally with event type, timing, sizes and aggregate counts only. Avoid per-frame disk writes, raw prompt logging and periodic diagnostic redraws. Keep the existing session usage report `/perf` separate from this developer benchmark.

## Rollout and test plan

### Small, reversible deliveries

| Order | Merge boundary | Evidence required | Fallback |
| --- | --- | --- | --- |
| 1 | Classic, anchors and local Find | Branch and context fallback, safe review return, folded output, no results, resize, exact copy | Disable Find and keep existing cards |
| 2 | Turn compaction, details and catch-up | Empty tree rule, same transcript, task comparison, linear-mode parity | Expanded presentation |
| 3 | Work links and file attribution | Replayed duplicate IDs, denied edits, dirty project and more than five paths | Read-only sidebar |
| 4 | Code first, file and hunk navigation, local evidence | All three widths, no model request, exact draft, long paths, binary fallback | Existing diff detail |
| 5a | Optional change notes and preview | Author, hunk and source linking, missing and stale notes, redaction, old providers and zero automatic sends | Hide notes and retain direct links |
| 5b | Verification evidence and handoff | Stale, old, partial, missing and interrupted records | Historical results with no current claim |
| 6 | Approval explanations | Existing key effect matrix, hostile resize, repeated keys, scope or target changes | Existing prompt and unchanged policy |
| 7 | Local check requests | Trusted identity and scheduler admission, rerun races, no imported execution | Read-only attempts |
| 8 | Timed questions and queue | Fake clock, draft and chip integrity, dispatch races | Current queue with no reorder |
| 9 | Live tasks and agents | Backpressure, eviction, orphaned jobs, worker attribution, incomplete cost | Snapshot-only details |
| 10 | Palette, display and keyboard | Review key conflicts, failed writes, theme rollback, assistive technology | Built-in map and current settings |
| 11 | Measured performance changes | Paired reports plus all correctness gates | Revert individual cache or scheduling changes |

Each boundary should leave a working TUI. Keep derived state disposable and persist only the settings or evidence an accepted feature truly needs. No migration of display folds or search history is required. Review any new stored or protocol field separately for compatibility, interrupted restore, redaction and headless behavior. Never change approval defaults, tool scheduling or model prompts simply to make the view easier to implement.

### Tests to add or extend

- **Renderer grid.** Extend [the modal review harness](../../../src/tui/widgets/modal/tests/review.rs) with Classic, Code first, Work, Find, note, evidence, approval and queue states. Render at 40 × 10, 50 × 16, 64 × 16, 80 × 24, 103 × 26, 104 × 26 and 140 × 40. Include a separate 40 × 8 decision test. Assert visible selected identity, actionable footer, reachable last line, absence of hidden actions and agreement between hit tests and paint. The gallery illustrates three sizes and a safety exception. The renderer needs its own tests.
- **Reducer and persistence.** Exercise duplicate IDs across runs, stale late events, a missing target, switch, restore, rewind and a request that resolves during another view. Inject a deterministic clock. Assert no unintended send, write, grant, rerun, queue duplication or current-pass claim. Include an older session lacking every new optional field.
- **Real terminal.** Use [the isolated verifier](../../../e2e/verifier.sh), a loopback provider, throwaway repositories and no real credentials. Retain paired PTY captures with terminal dimensions and exact key sequences. Add routes for Find → output → return, Classic → Code first → note → sources → exact draft, Work → file → hunk, missing note → preview → cancel, interrupted resume → stale → review, and queue edit → dispatch. Test mouse, keyboard, bracketed paste, Unicode, multi-file edits and completion during an approval.
- **Retain earlier fixes.** Keep [visibility and reflow](../../../e2e/cases/40_tui_regressions.sh) and [compact wizard](../../../e2e/cases/44_compact_wizards.sh) scenarios. Recheck hidden typing, offscreen autonomy, denied edit counts, final output characters, reading anchors and nested `.git` entries after each relevant change.
- **Local gates on future code.** Run `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets --all-features -- -D warnings`, `cargo test --locked`, `cargo build --release --locked` and `bash e2e/run.sh`. Test the release binary under the same isolated conditions before comparing performance. These are future implementation gates.

### Usability check before rollout

Compare equivalent but different sample projects to avoid teaching the answer on the first attempt. Recruit six maintainers as an initial qualitative check, alternate starting order and include people using a narrow terminal. Record wrong decisions, keystrokes, elapsed time and where each person hesitates. Treat the results as directional.

| Task | Success criterion |
| --- | --- |
| Find the earliest failing line inside a noisy run, then return to the unsent draft | Correct command, original source line and byte-identical draft |
| Identify a denied edit, an accepted edit and an unrelated local change | No mistaken attribution and no accidental file operation |
| State the branch, context used and next check from Classic | Correct ref and estimate, with no confusion between tokens and price |
| Explain the trim change and inspect hunk 2 | Identify the nonbreaking-space risk, distinguish a predicted example from a test, and recognize the second hunk lacks a note |
| Return to chat after reviewing a worker edit | Correct author, original draft and cursor, no model call |
| Resume after a newer local edit and say which checks apply | Only the matched scope is called current. The old result remains inspectable. |
| Explain a project grant and back out | Correct tool, target, duration and effect. No rule saved. |
| Move a queued message and identify the steering target | Correct pending ID, no duplicate send and no active draft loss |

**Default-change gate.** Stop rollout on any unintended consent, submission, deletion, misattributed change or false current verification. For the first two tasks aim for at least 20% lower median completion time without increasing errors. If compaction hides a failure or slows review, keep Classic and use expanded activity while correcting the fold rule. Human trials, the next benchmark and changes to the agent are still future work.
