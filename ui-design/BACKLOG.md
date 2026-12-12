# Web UI and parallel agents: task backlog

Work that is left after the web UI (#237) and parallel agents
(`189b2b21`, `c9432a7a`, `bc3556f8`). Each task is meant to be picked up on its own.
It says why the task matters, what to build, where to start, and how to know it
is done. Read [`SPEC.md`](SPEC.md) for the product intent and
[`docs/server.md`](../docs/server.md) for the wire contract before starting.

Build, run and verify with the `verifier-web` skill
(`.agents/skills/verifier-web/SKILL.md`). Every UI change ships with a
`node` check next to the existing ones, and every server change with a test in
`src/server/tests/`.

**Size:** S is under a day, M is one to three days, L is more.
**Priority:** P1 is the next to pick up, P2 can wait, P3 is nice to have.

## Overview

| # | Task | Area | Size | Priority |
| --- | --- | --- | --- | --- |
| 0 | ~~[Unknown cost shows as a negative amount](#0-unknown-cost-shows-as-a-negative-amount)~~ (done) | server, ui | S | — |
| 1 | ~~[Continue a busy-checkout session in its own worktree](#1-continue-a-busy-checkout-session-in-its-own-worktree)~~ (done) | server, ui | M | — |
| 2 | ~~[Preview a worktree before landing it](#2-preview-a-worktree-before-landing-it)~~ (done) | server, ui | M | — |
| 3 | ~~[Run the UI checks in CI](#3-run-the-ui-checks-in-ci)~~ (done: `web-ui` job) | ci | S | — |
| 4 | ~~[Check the embedded module graph in a test](#4-check-the-embedded-module-graph-in-a-test)~~ (done) | server | S | — |
| 5 | ~~[Investigate "Completion report · failed" on read-only answers](#5-investigate-completion-report--failed-on-read-only-answers)~~ (done) | agent | S | — |
| 6 | ~~[Choose isolation, mode and autonomy for a new agent](#6-choose-isolation-mode-and-autonomy-for-a-new-agent)~~ (done) | server, ui | M | — |
| 7 | ~~[Mark isolated peers in the agent's peer status](#7-mark-isolated-peers-in-the-agents-peer-status)~~ (done) | agent, storage | S | — |
| 8 | ~~[Keep the start queue on the server](#8-keep-the-start-queue-on-the-server)~~ (done) | server, ui | M | — |
| 9 | ~~[Quiet reconnect after landing](#9-quiet-reconnect-after-landing)~~ (done) | ui | S | — |
| 10 | ~~[Tidy landed sessions on Mission control](#10-tidy-landed-sessions-on-mission-control)~~ (done) | ui | S | — |
| 11 | ~~[Export a session transcript](#11-export-a-session-transcript)~~ (done) | server, ui | S | — |
| 12 | ~~[Image paste and attachments](#12-image-paste-and-attachments)~~ (done) | server, ui | M | — |
| 13 | ~~[Phone layout](#13-phone-layout)~~ (done) | ui | M | — |
| 14 | ~~[Settings page](#14-settings-page)~~ (done) | server, ui | M | — |
| 15 | ~~[Plan canvas](#15-plan-canvas)~~ (done) | agent, server, ui | L | — |
| 16 | ~~[Rewind and fork a session](#16-rewind-and-fork-a-session)~~ (done) | agent, storage, ui | L | — |
| 17 | [Desktop shell: native notifications, tray, hotkey](#17-desktop-shell-native-notifications-tray-hotkey) | desktop | M | P3 |
| 18 | ~~[Light theme](#18-light-theme)~~ (done) | ui | S | — |
| 19 | ~~[Split `app.js`](#19-split-appjs)~~ (done) | ui | M | — |
| 20 | ~~[Chat and Mission control polish](#20-chat-and-mission-control-polish)~~ (done) | ui | M | — |
| 21 | ~~[Present structured tool results distinctly](#21-present-structured-tool-results-distinctly)~~ (done) | server, ui | M | — |
| 22 | ~~[Mission control progress and verification](#22-mission-control-progress-and-verification)~~ (done) | server, ui | M | — |
| 23 | ~~[Chat edit cards and Review navigation](#23-chat-edit-cards-and-review-navigation)~~ (done) | ui | S | — |
| 24 | ~~[Consistent run errors and recovery](#24-consistent-run-errors-and-recovery)~~ (done) | server, ui | M | — |
| 25 | ~~[Restore the embedded asset budget](#25-restore-the-embedded-asset-budget)~~ (done) | build, server, ui | M | — |
| 26 | ~~[Command duration in chat](#26-command-duration-in-chat)~~ (done) | runtime, server, ui | S | — |
| 27 | ~~[Follow-up identity and delivery](#27-follow-up-identity-and-delivery)~~ (done) | protocol, storage, server, ui | M | — |
| 28 | ~~[Tool order and stopped state in snapshots](#28-tool-order-and-stopped-state-in-snapshots)~~ (done) | runtime, server, ui | M | — |
| 29 | ~~[Retry boundaries and withdrawn output](#29-retry-boundaries-and-withdrawn-output)~~ (done) | runtime, server, ui | S | — |
| 30 | ~~[Keep progress status out of saved chat](#30-keep-progress-status-out-of-saved-chat)~~ (done) | runtime, server, ui | S | — |
| 31 | ~~[Resolve model aliases in the picker](#31-resolve-model-aliases-in-the-picker)~~ (done) | server, ui | S | — |
| 32 | ~~[Keep side panels available on narrow screens](#32-keep-side-panels-available-on-narrow-screens)~~ (done) | ui | S | — |
| 33 | ~~[Keep the approval inbox truthful while loading](#33-keep-the-approval-inbox-truthful-while-loading)~~ (done) | ui | S | — |

---

## 0. Unknown cost shows as a negative amount

**Done:** the list and the unloaded session body report `null`, and
`formatCost` treats a negative amount as unknown.

**Why:** `GET /sessions` returns `cost_micros: -1` for a session whose model
has no pricing (for example the verifier's mock model). The storage
sentinel leaks into the API, while `docs/server.md` promises `null` for
unknown pricing (the `usage` event). The UI's `formatCost` only checks for
`null`, so cards show "$-0.00" instead of "cost unknown".

**What:**
- Map the sentinel to `null` in the session list. Check the unloaded
  `GET /sessions/{id}` `usage` the same way.
- Make `formatCost` treat any negative value as unknown, as a
  belt-and-braces guard.

**Where:**
- `src/server/http.rs` (the list builder around `"cost_micros": s.cost_micros`
  and the unloaded session body).
- `src/server/ui/assets/view.js` (`formatCost`).
- `docs/server-contract.json` fixtures.

**Done when:** an API test lists an unpriced session with
`cost_micros: null`, and a node check covers `formatCost(-1)`.

## 1. Continue a busy-checkout session in its own worktree

**Done:** `POST /sessions/{id}/resume` takes `isolation: "worktree"`; the
read-only bar and ⌘K offer "Continue in a worktree" while the session waits
for the checkout. Instead of a one-off message, the worktree environment
note tells the agent how its history's checkout paths map to the worktree,
in a line that stays stable for prompt caching.

**Why:** If the checkout is busy, a session that has already run gets 409
`slot_busy` and the UI shows it read-only until the checkout frees up. The
user cannot keep talking to it, even with free agent slots.

**What:**
- Add an explicit "Continue in a worktree" action for a session that waits
  for the checkout. It snapshots the checkout (uncommitted changes included)
  into a new recovery worktree, the same way a fresh session gets one, and
  binds the session to it.
- Never move a session silently. Its history refers to files in the checkout.
  The snapshot keeps those files as they are now, but the user must choose
  the move.
- Tell the agent once, at the next turn, that its working directory changed.
  The environment note from `bc3556f8` already covers the rest.

**Where:**
- `src/server/pool.rs`: `place`, `is_fresh`, `new_worktree`, `Placement`.
  Add a `resume_isolated` path, or a `Placement` choice passed from the API.
- `src/server/http.rs`: the resume handler. Add an option such as
  `{"isolation": "worktree"}` and document it in `docs/server.md`
  ("Parallel agents").
- `src/server/ui/assets/console.js`: the read-only message for `slot_busy`.
  Add the action there and in `palette.js`.

**Done when:**
- A pool test shows a session with history continuing in a worktree while
  the checkout holder works, with the holder unaffected.
- Live: the read-only banner offers the action and the session continues
  with " · worktree".

## 2. Preview a worktree before landing it

**Done:** `GET /sessions/{id}/worktree` returns the worktree's diff and a
dry-run merge status; the review view shows it with Merge / Keep branch /
Discard (Merge off on conflicts, files listed), and Mission control's
landing row gains Review.

**Why:** Merge, Keep branch and Discard act blind. The user cannot see what
an agent changed in its worktree before merging. A merge that conflicts is
refused and leaves only a message.

**What:**
- Add `GET /sessions/{id}/worktree`. It returns the diff of the result
  against the baseline (the review view's format) and a dry-run merge status
  against the current checkout: clean, needs three-way, or conflicts (with
  file names).
- In the review view, a worktree session reviews its worktree diff and shows
  the landing buttons with that status. Merge is disabled when there are
  conflicts, and the conflicting files are listed (SPEC gap G13).

**Where:**
- `src/recovery/implementation.rs`: `merge`, the three-way path, baseline
  and result refs. Factor out a non-mutating check.
- `src/server/http.rs`: `worktrees()` and the `POST /sessions/{id}/worktree`
  handler.
- `src/server/ui/assets/review.js` and `mission.js` (`#landing`).
- SPEC §5.3 and gap G13.

**Done when:**
- A server test covers a conflicting merge: the preview reports the
  conflicting file and the POST still refuses without changing the checkout.
- A node check covers the button state.

## 3. Run the UI checks in CI

**Done:** the `web-ui` job in `.github/workflows/rust.yml` runs
`checks/run.sh` on every push and pull request.

**Why:** The UI's pure modules are checked by `node` scripts that live in the
`verifier-web` skill (`checks/*.mjs`). CI never runs them, so a regression
in `mission.js` or `palette.js` passes `cargo test`.

**What:**
- Add a CI step that runs `.agents/skills/verifier-web/checks/run.sh`. It is
  Node 20+ only, with no npm dependencies.
- Or move the checks to `src/server/ui/checks/` and have a `#[test]` shell
  out to `node` when it is present, skipping with a message when it is not.
  Pick one and update the skill.

**Where:** `.github/workflows/rust.yml`,
`.agents/skills/verifier-web/checks/`.

**Done when:** a broken assertion in any check fails CI.

## 4. Check the embedded module graph in a test

**Done:** `module_imports_resolve_to_embedded_assets` follows static,
multi-line, side-effect and dynamic imports plus the modules `index.html`
names, and checks each is served as JavaScript;
`every_module_on_disk_is_embedded` catches a file nobody listed.

**Why:** Assets are listed by hand in `src/server/ui/mod.rs`
(`include_bytes!`). Without an entry for a new `import './x.js'`, the page
loads blank in release, and nothing fails before a manual run.

**What:** Add a unit test that parses every `import … from './…'` in the
embedded JS and asserts that each target is served, with a JavaScript MIME
type, under the CSP.

**Where:** `src/server/ui/mod.rs` (the asset table) and its tests.

**Done when:** removing an asset entry makes the test fail with the missing
module's name.

## 5. Investigate "Completion report · failed" on read-only answers

**Done:** not a worktree issue. The live prompt ("Without using any tools:
… Quote that line exactly, then create nothing.") was classified as a
workspace mutation because the intent classifier read "create" and missed
both negations. "<verb> nothing" no longer counts as a request for the
verb, and an explicit tool-free request is informational
(`negated_or_tool_free_requests_demand_no_action`).

**Why:** In a live run (deepseek-flash, worktree session), the agent answered
a question with no tool calls. The transcript ended with
"Completion report · failed — Run finished with unresolved tool or
verification failures". Nothing had failed. The agent also mentioned a
"harness completion note referencing leftover work". This may be a
completion-classifier false positive for worktree sessions: the worktree
snapshot holds the checkout's uncommitted files, which may look like
unfinished work from this run.

**What:**
- Reproduce with the `verifier-web` mock provider. Ask a question in a
  worktree session whose checkout has uncommitted changes.
- Find what marks the run failed. Changes the run inherited in its
  snapshot must not count as its own work.

**Where:** `src/agent/completion.rs` (and its tests),
`src/agent/run_loop.rs`, the recovery baseline (`RecoveryWorkspace`).

**Done when:** a regression test shows a no-tool answer in a worktree with
inherited changes ends as completed, not failed.

## 6. Choose isolation, mode and autonomy for a new agent

**Done:** the form has Auto / Own worktree /
Checkout, carried through the start queue to `POST /sessions/{id}/resume`
(`isolation`), with pool tests for both forced choices, and Code / Plan,
which switches a Plan agent with `POST /sessions/{id}/mode` before its
first message and opens the plan canvas (#15). Autonomy defaults to Ask and
offers only levels up to the operator ceiling. Each browser agent has its own
runtime knob, saved atomically with creation and restored on reload; changing
one agent never changes another. The console header and command palette edit
the selected agent through its scoped `/autonomy` endpoint, including during
a run. The legacy server-wide endpoint still controls sessions that inherit
its default, while explicit choices remain independent. Lowering the operator
ceiling clamps live policies and preserves the lower explicit choice.
Queued agents retain mode, isolation and autonomy; a raised session policy
holds the entry. The server-owned queue (#8) checks `max_autonomy` again
before starting and bounds explicit release by the level the user saw.
Verified across parallel runtimes, scoped tokens,
reloads, a real queued Plan/worktree start, and desktop/390×844 form and
palette controls. Rust tests cover isolation, policy separation, cap,
persistence and bounded admission; Node checks cover requests and queue holds.

**Why:** The New agent form only takes a task, a goal toggle and a model.
SPEC §5.6 also asks for isolation (own worktree or checkout), plan or coding
mode, and autonomy. Today a new agent gets a worktree only when the checkout
is busy, so two agents started in a row on an idle checkout do not both get
one.

**What:**
- Add an `isolation` field to session creation, honoured by
  `AgentPool::place`. "Own worktree" isolates even when the checkout is free.
- Add plan mode and an autonomy choice capped at the operator level, reusing
  the existing autonomy endpoint's cap.
- The form gets compact selectors; the defaults stay as today.

**Where:**
- `src/server/http.rs`: the create and resume handlers.
- `src/server/pool.rs`: `place`.
- `src/server/ui/assets/spawn.js`: `spawn`, the New agent form markup in
  `index.html`.
- SPEC §5.6.

**Done when:** pool tests cover a forced worktree and a forced checkout, and
the form round-trips the choices.

## 7. Mark isolated peers in the agent's peer status

**Done:** runtime attachment records the canonical execution root (migration
0025), including terminal session rotation and browser/headless resumes.
Peer context, the `peers` tool and the terminal picker append `(own worktree)`
only for a separate root. Heartbeats and file edits preserve the marker;
reattaching in the checkout clears it. Legacy presence stays unmarked.
Mixed-peer, cache-stability, root-rebinding and real pool tests pass, along
with the full Rust suite and strict clippy. The live TUI regression
`e2e/cases/38_peer_worktrees.sh` verifies the aligned picker rows.

**Why:** Each agent sees the other sessions in its project
("### Other bonsai sessions in this project") and is told to avoid
duplicating claimed work. It cannot tell which peers edit the checkout and
which edit their own worktree. Same-file overlap with a worktree peer only
matters at merge time.

**What:**
- Store each peer's execution root, or just an "isolated" flag, with its
  registration.
- Render ` (own worktree)` after the peer's state.
- Keep the line stable during a run. The block is in the cached prompt
  prefix, and changes cost cache hits (see the comment in
  `render_peer_status`).

**Where:** `src/peer.rs` (`PeerBus`, `PeerOverview`),
`src/agent/controls/outgoing.rs` (`render_peer_status`),
`src/runtime.rs` (where `PeerBus::new` is built; `project_root` differs from
`session_project_root` for worktrees).

**Done when:** a unit test renders a mixed list with the marker only on
worktree peers.

## 8. Keep the start queue on the server

**Done:** the pool supervises a durable FIFO queue, independent of browser
connections. Migration 0024 stores the complete first-message intent, goal,
model selection, mode, isolation, approval bound and private authorization
reference. Scoped session lists project the same queue to every tab;
POST/DELETE endpoints admit, confirm and remove exact entries idempotently.
The worker reuses normal runtime construction, worktree placement, ownership
and permissions; expired/revoked access, increased autonomy, altered sessions
or start failures hold the entry. Restarts require explicit confirmation,
and durable command IDs prevent replay of an already admitted first message.
The UI no longer owns a pump or a sessionStorage queue; queued consoles show
the request preview and held reason, with editing disabled.

Verified with client-free parallel-pool execution, cancellation/replacement,
scope filtering, authorization and policy changes, shutdown/restart recovery
and crash deduplication tests. The full Rust suite, strict clippy, migration
guards and 20 UI checks pass. Live browser checks confirmed the same queue
in two tabs, phone removal, a queued Plan/worktree start after closing its
original tab, and explicit restart confirmation with its request preserved.

**Why:** Queued agents ("starts when a slot frees up") live in the tab's
`sessionStorage`. The page's pump (`pumpQueue` in `app.js`) starts them.
Close the tab and they never start; two tabs keep two queues.

**What:**
- Add a server-side queue in `AgentPool`. Its entries are a session, a first
  message and an optional goal.
- When a slot frees, the pool starts the next entry. Expose the queue in the
  session list and add `POST`/`DELETE` endpoints.
- The UI renders the server queue and drops its own pump and the backoff
  logic (`pumpRetryAt`).

**Where:**
- `src/server/pool.rs` (`release_locked`, `forget`: the points where a slot
  frees).
- `src/server/http.rs`.
- `src/server/ui/assets/mission.js` (`readQueue`, `nextToStart`,
  `pruneQueue`) and `app.js` (`spawn`, `pumpQueue`).
- `docs/server.md`.

**Done when:**
- A pool test fills every slot, queues a third agent, finishes one run and
  sees the queued agent start with no client involved.
- The UI shows the same queue in two tabs.

## 9. Quiet reconnect after landing

**Done:** `detachStream` ends the open session's stream on purpose before
a landing or a model switch; success reattaches with a fresh select,
failure resumes the same stream in place.

**Why:** Landing a worktree unloads its session. The event stream drops and
the top bar flashes "Reconnecting…" before the session reattaches. It looks
like an error.

**What:** When the client caused the unload (landing, model switch), close
the stream on purpose and reattach without the reconnecting state.

**Where:** `src/server/ui/assets/landing.js` (`landWorktree`), `console.js`
(`select`, `detachStream`, `setLink`), `sse.js`.

**Done when:** live, Merge or Discard on an open worktree session shows no
"Reconnecting…".

## 10. Tidy landed sessions on Mission control

**Done:** the session list reports `landed` (`{outcome, branch}`); cards
say "Merged into the checkout", "Kept as <branch>" or "Worktree
discarded", and finished landed agents fold under "Show older".

**Why:** After a merge or discard, the card stays in Done like any other
session, so Done fills with finished worktree runs (SPEC §11, open question
on auto-archive).

**What:**
- Show the landing outcome on the card: merged, kept as `<branch>`, or
  discarded.
- Collapse landed sessions under "Show older".
- Do not delete anything.

**Where:** `src/server/ui/assets/mission.js` (`boardColumns`, the card
render). The list API already returns `worktree.state`.

**Done when:** a node check covers the grouping and the outcome label.

## 11. Export a session transcript

**Done:** `GET /sessions/{id}/export?format=markdown|json` (sample in
`docs/server-contract.json`); the console's Usage section and the palette
("Export transcript as Markdown/JSON") download the file, read-only
sessions included.

**Why:** Issue #247. Users want to share a run, or keep one outside bonsai.

**What:**
- Add `GET /sessions/{id}/export?format=markdown|json`. It is read-scope
  only and reuses the stored transcript.
- Add a palette command and a console menu entry that download the file.

**Where:** `src/server/http.rs`, the storage transcript loaders,
`src/server/ui/assets/palette.js`, `docs/server.md`.

**Done when:** the server contract fixtures include the endpoint, and the
UI downloads a Markdown file with the expected headings.

## 12. Image paste and attachments

**Done:** Attach, clipboard paste and composer drop create removable,
per-session drafts. Static PNG/JPEG/WebP messages accept four images, up to
5 MiB each and 10 MiB combined, including image-only input. The existing
catalog/provider vision check refuses unsupported models without losing drafts.
Validation checks actual bytes, dimensions and animation on bounded blocking
workers before the mutation fence. Accepted blobs and thumbnails are saved
atomically with command receipts; small session-owned references survive
history, exports, TUI round trips and goal follow-up delivery. Unknown delivery
never auto-resends images. Authenticated previews load near the viewport,
release their object URLs when hidden or removed, and fetch originals on click.

**Verified:** real mock requests receive user-role image parts. Browser checks
cover image-only sending, saved thumbnails after restart, original dimensions,
screenshot paste, removal, size refusal, a text-only model keeping its draft,
switching back to a vision model, and drafts staying in their own chat. A
390 × 844 phone check keeps the composer on the bottom without overflow; no
browser console errors. Rust and Node checks cover receipts, cold delivery,
access scopes, MIME/animation/pixel limits and asynchronous draft races.
Formatting, strict Clippy, all 5,186 locked Rust tests, 30 source/compiled UI
check groups, asset compiler boundaries and migration guards pass. Terminal
delivery replay, plan reload, delegation and isolation checks also pass. A
1 MiB image retains its original bytes across runtime reload while its chat
snapshot stays about 3 KiB.

**Why:** SPEC gap G6. The composer accepts text only, although
`ToolOutput::Image` and providers with vision exist.

**What:**
- Accept pasted or dropped images, size-capped, sent with the message as
  base64 parts.
- Show thumbnails in the composer and the transcript.
- Refuse them for models without image input, using the models.dev
  capability.

**Where:** `src/server/http.rs` (the message handler and its body limit),
`src/protocol/`, `src/server/ui/assets/console.js` (the composer), `view.js`.

**Done when:** a server test posts an image message to a mock provider
that records it, and the UI shows the thumbnail.

## 13. Phone layout

**Done:** below 600 px, Mission control becomes a Needs you / Running /
Recent list and New agent folds into a disclosure. The console has a compact
run header, a sticky steering composer with Stop, and touch-sized approvals.
Model and autonomy choices remain in the command palette. Verified against
the isolated mock server at 390×844: approvals, sending, Stop, no horizontal
overflow, 44 px minimum controls (48 px primary approvals), and draft
preservation when switching to and from desktop. `checks/phone.mjs` covers
grouping, retained session states, older agents and header context.

**Why:** SPEC §5.5: answer and steer away from the desk. There are
breakpoints at 1,100 and 760 px, but no phone layout: no 44 px targets,
and Mission control is still a board.

**What:**
- Below 600 px:
  - a single column;
  - Mission control as a "Needs you / Running / Recent" list;
  - large prompt buttons;
  - a sticky "Steer the run…" composer with Stop.
- No hover-only controls.

**Where:** `src/server/ui/assets/style.css`, `mission.js`, `app.js`. The
mockup is `ui-design/mockups/e-mobile.png`.

**Done when:** verified at 390×844 with the browser pane's mobile preset.
Every control is reachable and at least 44 px.

## 14. Settings page

**Done:** `/settings` deep-links, with header and palette navigation. For
the single-workspace server it shows the canonical project's path, persisted
trust, last activity and session count; read-only agent limits and idle policy;
browser-local notification choices by event kind and display density; and the
Bonsai/API versions. `GET /about` requires workspace-wide read scope and never
loads a runtime or changes policy. Credentials stay in the TUI. Background
alerts use the session list's question count and latest completion status.
Verified on desktop and at 390×844, including preference changes, Back/Forward
during a run and 44 px controls. Node checks cover routing and preferences;
server tests cover scope, trust, metadata and refusal to mutate settings.

**Why:** SPEC §5.7. The agent limit (`--agents`), notification choices and
project trust state are only visible from the CLI or scattered in the UI.

**What:**
- A settings view with:
  - projects and their trust (read-only, D2);
  - limits (agents, read-only unless the server allows changing them);
  - notifications per event kind;
  - appearance;
  - versions (`Bonsai-API-Version`).
- No credential fields.

**Where:** `src/server/ui/assets/` (a new `settings.js` plus a route in
`route.js`), `src/server/http.rs` (a status/about endpoint if one is
missing).

**Done when:** `/settings` deep-links and a node check covers the route.

## 15. Plan canvas

**Done:** `POST /sessions/{id}/mode` (coding / planning) and
`POST /sessions/{id}/start` (the TUI's `/start`, whole plan or one phase);
`/s/<id>/plan` shows the Document view live from `plan` events: outline
with the part being drafted, phases and tasks, open questions, findings,
the planner chat and its composer, Markdown export, and "Start coding →".
The New agent form starts a Plan agent; the palette opens the canvas,
switches agents and starts. Task checkboxes toggle through
`POST /sessions/{id}/plan/tasks` (by position, revision-checked, saved).
The mode is kept with the session and comes back on reload.
Save freezes the displayed revision in the existing plan library; re-saving
updates its linked entry. `/plans[/<id>]` offers filtering, pagination,
snapshot preview and Markdown export. Opening a snapshot creates an unloaded
planning session with no previous conversation; Start coding is explicit and
marks the library entry started. Library access is scoped to the canonical
workspace and needs workspace-wide read/control tokens. The canvas also has
a visible planner Send button and keeps drafts per session.
Selection comments (G10) bind to the exact source range and revision, with
“Revise section” and “Add as finding” sent through the read-only planner.
Pending comments stay with their session and survive a stale revision so the
user can select the current text without retyping. Section Comment buttons
provide keyboard/touch access; associated section findings can focus the
document. The API rejects spoofed quotes, stale ranges and busy sessions,
and accepted retries reuse the original run.
Board projects phases as columns; Graph shows dependency arrows grouped by
phase. Both share Document's tasks and revision-checked status changes
(todo, in progress, done), and task labels focus the corresponding Document
row. The model now stores stable task IDs, file metadata and dependency IDs
(G9); invalid references and cycles fail atomically, deleting a task removes
its incoming references, and older checklists retain their original wire
shape with no invented edges. Rich metadata survives active-session storage,
saved snapshots, reopening and Markdown export; the terminal canvas renders
in-progress state, files and dependencies too.
Verified on desktop and at 390×844: keyboard view tabs, task inspection,
status synchronization, server restart, saved-plan preview/export/reopening,
44 px touch controls and the vertically scrolling phone canvas/planner.
Node checks cover layout and request payloads; Rust tests cover validation,
compatibility, persistence and the revision-checked API; the isolated TUI
regression (`e2e/cases/37_plan_graph.sh`) verifies rendering and resume.

**Why:** SPEC §5.4. The plan agent and the plan model exist (`src/plan.rs`,
`plan` events are already published), but the browser cannot see or shape a
plan.

**What:**
- Start with a read-only Document view rendered from `plan` events, plus
  "Start coding →" (the TUI's `/start`).
- Then add task-status toggles.
- Board and Graph use stable dependencies in the plan model (G9, implemented).
- Selection comments use structured planner input (G10, implemented).

**Where:**
- `src/plan.rs`.
- `src/server/contract.rs` (`SessionEvent::Plan`).
- `src/server/ui/assets/store.js` (apply `plan` events).
- A new `plan.js`.
- The mockup is `ui-design/mockups/f-plan-canvas.png`.

**Done when:** a plan-mode session shows its plan live in the browser, and
"Start coding" switches the session to coding mode.

## 16. Rewind and fork a session

**Done** — Unix server runtimes now record the same retained turn
checkpoints as the TUI and headless surfaces, before text/image prompts and
plan comments. Each checkpoint keeps the prior model context, absolute
transcript position and observed file journal in the agent's execution root.
Positions include archived rows and pending text without copying the transcript;
image-only prompts have a visible label. The checkpoint/rewind API now adds
metadata-only listing, owner/idle checks, revision fencing, durable duplicate
receipts, fresh saved trust checks, and stream resync. A failed file/state
commit blocks execution and automatic unloading until local recovery; a
server restart alone does not reconcile it. The browser now offers a
conversation/files/both picker from Review, run context and the command
palette, with explicit archive loading, stale/conflict recovery and retained
receipts for uncertain results.

**Fork** copies the transcript and model context before a retained message
into an independent session. The branch shares the cache-routing key, keeps
earlier attachments and starts in Ask mode in its own worktree. Files follow
the current project checkout. The parent stays available through Open parent.
The session, worktree link and receipt are saved together.

A live browser check forked a two-turn chat before its second message,
approved a write inside the fork, reviewed the diff and returned to the
original draft. The new file existed only in the fork. API tests compare
stable IDs, model input, routing keys and image access across the boundary.
Actual cache hits depend on the provider.

**Verified so far:** a real optimized browser session creates a file through an
advertised Allow once decision. After stopping that isolated server, the
existing headless rewind consumes its saved checkpoint and restores both code
and conversation. The dirty starting file, a later unrelated user file, and
the Git index remain unchanged. Unit/API coverage exercises resume, duplicate
receipts, interruption, buffered transcript boundaries, image prefixes and
selected plan comments.
Live API/browser verification also restores code and conversation without a
model call, refreshes the open transcript, and preserves the focused draft,
usage totals, dirty baseline, unrelated edits and index. Eleven rewind-focused
API/recovery/surface tests pass, including stale runtime revisions, foreign
checkpoints, revoked trust, conflicting edits, metadata-only listing, replay
reset, duplicate receipts and a failed commit that blocks further execution.
Browser verification exercises all three restore modes, including a lost
response followed by the identical saved receipt. Drafts remain editable and
new messages wait for an uncertain result. Stale selections require a refreshed,
explicit selection. Review and palette entry points, explicit archived-session
loading without model work, empty checkpoints, keyboard wrap/Escape, and
390px light/dark layouts are verified against the optimized app.
An access-denied receipt check also retains the original request; restoring
access returns the same saved result. All 5,201 Rust tests and 33 UI check
groups pass, including the optimized embedded modules; formatting and strict
Clippy are clean, and the embedded UI stays below its 100 KB gzip budget.

**Why:** SPEC gap G8, issues #9 and #34. Browser recovery must reuse the
TUI/headless rewind guards (#238). Forking would also let a
session with history move to a worktree cleanly (compare task 1).

**What:**
- Fork a session at a message: a new session with the prefix transcript in
  its own worktree.
- Rewind restores the files to that point through the recovery baseline.

**Where:** `src/storage/` (session snapshots), `src/recovery/`,
`src/agent/` (history), `src/server/http.rs`, the UI transcript.

**Done when:** a forked session keeps the parent's cached prefix and edits
its own worktree, and the parent is unchanged.

## 17. Desktop shell: native notifications, tray, hotkey

**Why:** SPEC phase 8. The desktop app wraps the web UI, but notifications
go through the browser `Notification` API and need a permission the webview
may not grant. There is no tray and no global hotkey.

**What:**
- Route `notify.js` alerts to a Tauri command when it runs inside the app.
- Add a tray icon with the count of sessions waiting on you.
- Add a global hotkey that focuses the app.

**Where:** `desktop/src/main.rs`, `desktop/tauri.conf.json`,
`src/server/ui/assets/notify.js`. Build and run with `cargo run -- ui` (see
the skill).

**Done when:** on macOS, an approval in a background session raises a
native notification that opens the session.

## 18. Light theme

**Done:** System is the default, with Light/Dark overrides under Settings →
Appearance. The preference is stored locally, follows system changes when
unoverridden, and updates other tabs at the same UI address. A small same-origin
startup script applies the choice before styles load; CSP still forbids inline
scripts. Both schemes use semantic tokens for text, controls, diffs, notices,
dialogs and markers, including previously hard-coded colors.

**Verified:** the isolated browser run covers Mission control, approvals, chat,
Review and plan graphs, plus 390 px phone chat and context drawers. Switching
themes preserves the chat draft and bottom-anchored composer. A second tab
inherits the saved choice, receives changes live, and keeps it after reload;
System matches the current dark system preference. Pure checks cover both
system schemes, manual overrides, invalid/blocked storage, startup ordering,
classic-script compatibility and text/control contrast thresholds.
Formatting, strict Clippy, all 5,190 Rust tests, and all 32 source and compiled
UI check groups pass; the optimized UI also passes the asset compiler checks.

**Why:** SPEC §11 open question; the tokens are dark only.

**What:**
- Add a light token set in `style.css` that follows
  `prefers-color-scheme`, with a manual override in settings (task 14).
- Keep contrast at WCAG AA.

**Where:** `src/server/ui/assets/style.css` (the `:root` tokens).

**Done when:** both schemes look right in the browser pane's light and dark
emulation, on Mission control, the console and review.

## 19. Split `app.js`

**Done** — `app.js` holds boot and state. `workspace.js` coordinates Mission
control, navigation and rendering. `console.js` owns the selected session,
stream and composer. `session-views.js` handles review, plans and the library.
`spawn.js` owns launch retries and the queue. `landing.js` confirms actions
and restores the stream after worktree operations.

Cargo discovers the modules in `src/server/ui/assets/` and generates the asset
registry. `index.html` preloads each module. The web verifier checks launch
retries, queue controls, cancellation and reattachment in `agent-actions.mjs`.
A live run with one slot exercised approval, automatic queue advancement,
review, merge with an unsent draft, and saving a plan to the library.

## 20. Chat and Mission control polish

**Done:** the console uses one conversation scroll area above a bottom-anchored,
growing composer on desktop and phones. Approvals stay beside the related
activity. User turns, assistant prose, Markdown headings, reasoning, terminal
output and completion reports have distinct hierarchy, following mockup A2.
Command cards separate the executed command from its output and exit status.
Long logs preview 20 lines and load the remaining output on expansion, using
the conversation's scroll area. Opening a disclosure keeps its heading in place.
Live tool previews replace their previous snapshot instead of duplicating lines;
expanded output and keyboard focus survive updates while the command runs.
Hidden context sections stay hidden. The latest turn uses measured geometry so
long replies follow correctly; older turns keep the off-screen rendering budget.
Drafts stay with their session, and empty, duplicate or busy ordinary sends are
disabled while active goals still accept steering.
Readers above the end get a keyboard-accessible Jump to latest control with an
unread item count; streamed chunks count once per item. Paging older history
does not add unread work, and resync respects whether the reader was following.

Mission control follows mockup C's approvals rail and four-column board without
a second sessions sidebar. New agent is collapsible, the form controls align at
each breakpoint, and first use has a clear action. Column colors and counts
separate running, needs-you, paused and finished agents.

**Verified:** the isolated mock-model run covers desktop (1280×720), tablet
(700×900) and phone (390×844) layouts, approvals in chat and the inbox, terminal
and Markdown rendering, long replies, reading during streaming, bounded drafts,
session switching, Stop and review. Node checks cover composer admission, scroll
geometry, command presentation, heading safety and plan-selection offsets.
The follow-up navigation check covers a 60-line terminal log, keyboard expansion
and collapse, unread updates during a mock run, keyboard jumping without losing
the draft, 44 px phone targets, and following after an idle runtime is reloaded.

## 21. Present structured tool results distinctly

**Why:** the console now separates conversation, commands and edits, but
`renderTool` still falls back to one raw preview for `context`,
`background_task`, `subagent` and `wait` payloads. SPEC §5.2 calls for distinct
rows/cards, provenance labels and inspectable output.

**What:**
- Render context provenance explicitly, including the untrusted source, with
  collapsed content that remains inert text.
- Give background tasks, subagents and waits readable titles, identifiers and
  state, instead of treating their messages as terminal output.
- Add reliable read-only output/child-transcript references to the contract
  before offering inspection links. A `subtask_id` is not a session route;
  never guess a session id from a message or fabricate an output link.

**Where:** `src/server/ui/assets/view.js`, `src/protocol/mod.rs`, the server
controller and `docs/server.md`. Reuse the current engine and permission path.

**Done when:** each structured type is visibly distinct in the mock-model
verifier on desktop and phone; untrusted context is labelled and safe; output
and child-transcript inspection use checked API references and work for active
and completed work. Cover new contract fields/routes with server tests and
client classification with Node checks.

**Implemented:** context has explicit provenance and an inert disclosure;
background tasks and delegated agents have distinct activity cards with
invocation-owned, read-only inspection; waits have a quiet inline row. Captured
output and recent child activity survive session persistence without rebinding
reused task ids. Successful launches are committed in transcript order, and
waits retain their typed content after reload.

Verified in the isolated mock-model app on desktop and at 390×844: active and
completed inspections, archived evidence after a server restart, safe untrusted
context, preserved drafts across Mission control navigation, keyboard expansion,
44 px refresh targets, no horizontal overflow and the composer at the bottom.
The contract documents bounded recent child activity rather than claiming a
separate persisted child session or a complete child transcript.

## 22. Mission control progress and verification

**Why:** cards lacked the objective, todo progress and verification evidence
specified in §5.1. Cached briefs did not survive a fresh browser origin, and a
completed run could look verified merely because a verification record existed.

**Implemented:** a batched session-list projection returns the saved objective,
todo counts and only the latest report's verification state, freshness and check
counts. Loaded sessions overlay live todo counts, sanitized activity and usage
without waiting for the engine mutex. Unknown pricing stays unknown during a
run. Cards show progress with cancelled work separate, agent-slot usage and
explicit evidence labels; active goals with no run say "Ready to start".
Console completion cards use the same evidence classification. Board refreshes
preserve keyboard focus on the same agent or action.

**Verification:** the real mock-model progress scenario changes 1/4 to 3/4
completed with one cancellation. Desktop, 700 px tablet and 390 px phone checks
cover the board, live unknown pricing, saved objectives after restart, keyboard
focus across column moves and viewport changes, and no horizontal overflow.
Separate seeded display fixtures cover fresh, partial, stale, failed and blocked
verification; they are visual fixtures, not claims that a real check ran.
Server tests cover bounded metadata, privacy, latest-report replacement and live
reads while the engine is busy; Node checks cover classification and counts.

## 23. Chat edit cards and Review navigation

**Why:** SPEC §5.2 calls for eight lines from the first hunk, additional files
and an Open diff action. Chat showed twelve lines across hunks, hid extra file
names, and offered no file-specific Review link. Worktree Review also reset a
requested path while its asynchronous preview loaded.

**What:** list each changed file with its status and counts, keep the first
preview short, load additional previews on expansion, and open the chosen file
in Review. Preserve explicit file selection while fetching and explain missing
text diffs. Move keyboard focus into Review on entry and back to the originating
action on close, retaining review text selection during refreshes.

**Done when:** Node checks cover multi-file and first-hunk selection, pending
previews and missing paths. The isolated mock-model app demonstrates real patch
results, both file links, inert source text, comment entry and keyboard return
on desktop and phone, including a worktree preview.

**Implemented and verified:** real two-file patches in the checkout and an own
worktree show eight preview lines, lazily expanded additional changes, per-file
counts and file-specific links. Desktop and 390 px phone checks cover both file
links, inline notes, preserved drafts and disclosure state, focus on entry and
return, 44 px actions, the bottom composer and no horizontal page overflow.
Worktree checks cover the second file surviving the initial asynchronous fetch
and a reverted file displaying an explicit missing-diff message. Source markup
stays inert, and neither run produced browser errors.

## 24. Consistent run errors and recovery

**Why:** SPEC §5.2 calls for a sanitized error line with Retry once its run
ends. Live errors dropped their class code, stored error command output became
an ordinary notice, and snapshots/downloads could expose local diagnostics.
Provider failures also produced a failed recap without publishing an error.

**What:** give live, archived and exported errors the same fixed class and
message; publish provider execution errors before persisting completion. Show a
distinct error row with a recovery action only on the latest failed turn. Retry
continues the conversation from completed work, retains the draft and reuses an
idempotency key after uncertain delivery. The server fences recovery to the
displayed run, idle execution and a failed outcome; it never queues into a goal.

**Done when:** server tests cover safe projections and downloads, resume,
duplicate requests, stale/finished runs and busy goals. Node checks cover
terminal-only actions, lifecycle fallback and receipt reuse. The real mock-model
app demonstrates a completed write followed by failure, safe error styling,
preserved draft/work, keyboard recovery and no historical Retry after success
on desktop and phone, including a server restart.

**Implemented and verified:** real writes followed by provider failure retain
their edit cards and show a distinct error row. Keyboard Retry starts a normal
continuation that reads the existing file, keeps the composer draft and focuses
it again. Desktop and 390 px phone checks cover live and archived recovery after
a server restart, 44 px retry targets, the bottom composer, no stale historical
action after success, no leaked diagnostics and no browser errors. Controller
or persistence failures still require local recovery and offer no Retry.
The fixture reads the file before completing, preserving the completion guard
and checking that the write is not replayed. All 5,153 Rust tests and 25 Node
check groups pass, with formatting and strict Clippy clean.

## 25. Restore the embedded asset budget

**Done:** Cargo compiles the 22 embedded assets to 74,922 gzip bytes (243,458
bytes uncompressed), below SPEC and issue #237's 100 KB budget. The Rust asset
compiler removes JavaScript formatting and renames local bindings while
preserving public properties, readable source and the module graph. Every
profile embeds deterministic gzip copies without a separate frontend build.
Missing or computed imports, malformed JavaScript and a gzip total of 100,000
bytes or more fail the build.

Static responses negotiate gzip or identity with quality values, representation
ETags, `Vary: Accept-Encoding`, HEAD and conditional requests. API responses and
event streams keep their existing behavior. CI checks both source and compiled
modules, including compiler rejection cases and deterministic output.

**Implemented and verified:** the actual optimized server passes desktop and
390 px phone checks for multi-file edits and Review focus, saved review notes,
plan document/board/graph views, settings, Mission control and failure recovery
with a preserved draft and bottom composer. Browser diagnostics are clean.
All 5,157 Rust tests and 25 Node check groups pass, with formatting and strict
Clippy clean; the same Node groups also pass against Cargo's compiled assets.

## 26. Command duration in chat

**Why:** SPEC §5.2 calls for command duration beside the exit code. The engine
already records tool chronology, but live results omitted it and the client
dropped it from saved transcript entries.

**Done:** tool results publish the recorder's exact timing under the
subscription fence. Terminal summaries and expanded details show the recorded
duration, preserving it across snapshots and earlier-history pages. The UI
prefers monotonic duration over wall timestamps, and unavailable timing stays
unknown, including results without a start callback. The terminal label stays
on one line beside long commands on narrow screens.

**Implemented and verified:** real success and failure commands show matching
duration in their summary and exit details. Desktop and 390 px phone checks
cover saved history after a server restart, long output folding, safe stderr,
keyboard disclosure, a bottom composer and no horizontal overflow. Browser
diagnostics are clean. All 5,159 Rust tests and 25 Node check groups pass, with
formatting and strict Clippy clean; the same Node groups also pass against
Cargo's compiled assets and the asset compiler's boundary checks pass.

## 27. Follow-up identity and delivery

**Why:** SPEC §5.2 calls for queued follow-ups to show delivery on the message
itself. The old UI showed no accepted text until delivery and appended a
disconnected notice afterward; reconnects lost that association.

**Done:** follow-ups carry stable run/request identity and typed delivery evidence.
Admission receipts retain their text through an abrupt server loss even when
no transcript checkpoint exists. Live updates replace the accepted row, while
equal text from distinct requests remains distinct. The composer counts the
current run's queue independently of transcript paging. A lost HTTP response
reuses its receipt; a new acknowledged Send creates a new request.

Delivered, not-delivered and uncertain messages survive saved history, exports
and TUI projection. A crash without receipt evidence says "Delivery unknown
(run interrupted)". Unsent and uncertain input never becomes model history or
an automatically restored execution queue.

Verification covers two identical queued requests, Mission control navigation,
delivery after approval, Stop, abrupt server termination with no transcript
checkpoint, JSON/Markdown exports, 390 px phone geometry and clean browser
diagnostics. The isolated TUI case restores all labels and checks actual model
requests for absence of unsent input.
All 5,162 Rust tests and 26 Node check groups pass, with formatting, strict
Clippy and migration immutability guards clean. The same Node checks pass on
Cargo's compiled assets. The TUI resume case passes and runs in Linux CI.

## 28. Tool order and stopped state in snapshots

**Done:** the recorder inserts tools when they start and updates them in place,
so reverse completion order and later follow-ups cannot move their cards.
Terminal settlement runs after the worker and children drain, before the saved
snapshot and completion report. It publishes the same interrupted status and
recorded timing that reloads use, preserving partial typed output and inspection
references. Older completed transcripts reconcile unfinished rows without
inventing historical timing or changing an actual live tail. ACP keeps an
explicit interruption label and partial output, with authorization audit lines
excluded from editor cards.

Snapshot replacement restores open tool/terminal disclosures and keyboard focus
only for unambiguous invocation identities in the same session/run. Start events
carry the recorder's exact start time; reused or unknown legacy identities cannot
steal focus. A bounded mock fixture exercises a natural oversize-event resync.

**Verified:** real approval, queued follow-up, Mission navigation, Stop and a
server restart keep the write before the follow-up and show Interrupted after
reload. A large terminal result triggers a fresh snapshot while its outer log
and full-output disclosure remain open and the output summary stays focused.
Desktop and 390 px phone checks keep the composer at the bottom with no horizontal
overflow or browser errors. The isolated TUI delivery/resume case also passes.
All 5,168 Rust tests and 27 Node check groups pass, with formatting, strict
Clippy and migration guards clean. The same Node checks pass on Cargo's compiled
assets, including compiler determinism, invalid-input and size-budget checks.

**Why:** during follow-up verification, reopening a running approval session moved its
in-flight write below the follow-ups accepted after that write began. Reopening
the stopped session also showed the same tool as "Running" beside a persisted
"Run interrupted" report. The live client had correctly settled it.

## 29. Retry boundaries and withdrawn output

**Done:** loaded snapshots capture the absolute attempt boundary with their
watermark. The client maps it before expanding tool groups and tracks text by
identity, so reconnects and older pages cannot make earlier answers disposable.
Only assistant/reasoning text from the discarded attempt is withdrawn; tools and
follow-ups remain. A quiet, local Retried notice explains visible withdrawals,
coalesces consecutive retries and omits empty ones. Terminal lifecycle paths
close the attempt even when no completion report could be written.

**Verified:** the regression check failed against the earlier reducer and now
passes. Server tests cover prefix history, coherent subscription/discard ordering,
absolute paged boundaries and SSE snapshots. A real mock provider connection
closes without a terminal frame: navigating through Mission control before the
retry preserves earlier answers and composer drafts on desktop and a 390 px
phone, removes the partial reasoning, and shows Retried. The composer remains at
the bottom with no horizontal overflow or browser errors. Exported JSON retains
earlier answers and excludes discarded text/reasoning. All 5,170 Rust tests and
28 source/compiled Node check groups pass; formatting, strict Clippy, compiler
boundary checks and migration guards are clean.

**Why:** a snapshot forgot where the current provider attempt started. A later
`attempt_discarded` could remove earlier assistant messages too. Paging older
entries also shifted the client's numeric boundary. The design's Retried notice
was absent, so a response could disappear without explanation.

## 30. Keep progress status out of saved chat

**Done:** execution progress uses the transient sink path; durable warnings and
results use an explicit `notice` event. Both live and recorded notices now appear
in the transcript, with terminal controls removed and recognized credentials
redacted. Retry, compaction, self-review and verification-start progress no longer
create history rows. A coherent snapshot restores the current progress line while
running and clears it after terminal lifecycle transitions.

Older recorded progress is reconciled by matching complete, known internal
messages. Warnings, command output, quoted progress, user messages, compaction
summaries, errors and completion reports remain available. No migration or broad
deletion of status-tagged evidence is needed. The ACP decision and server contract
document the new notice event explicitly.

**Verified:** the actual session from retry verification contained three stale
progress rows. Reopening it with this build keeps the earlier answers and removes
all three lines. A new transport drop and 429 backoff show current progress in
Mission control and restore it on reopening the chat. Success and Stop clear it;
a verification warning from a real source-file edit remains after reopening and
in JSON/Markdown exports, alongside the interruption report. Desktop/390 px phone
checks keep the composer at the bottom with no horizontal overflow or browser
errors. Tests cover legacy filtering without losing evidence, coherent live
snapshots, notice persistence and known-credential/control sanitization.
All 5,175 Rust tests and 29 source/compiled Node check groups pass, with formatting,
strict Clippy, asset compiler boundary checks and migration guards clean. The
isolated TUI truncation/recovery case also passes.

**Why:** retry verification showed `[transport error] retrying in 1s` in a
previous completed turn after reopening chat. It had correctly disappeared from
the live status line. SPEC §5.2 calls for status to be replaced live and never
persisted as history; snapshots previously turned recorded progress into notices.

## 31. Resolve model aliases in the picker

**Done:** session-list entries project a nullable `model_choice` through the
engine's catalog, restricted to the same connection's offered models. The picker,
command palette, New agent default and Review-derived work use the offered id;
saved model ids stay unchanged. Unknown or retired selections retain their
disabled unavailable option. Reads never load a runtime or broaden the model
choices accepted by mutations.

**Verified:** the initial mock session keeps its raw `mock-model` id while the
picker and palette select `openai-compatible/mock-model`. Selecting the current
palette entry leaves the session in place, and an image-only message reaches the
vision model. An isolated historical unknown model retains its unavailable
marker. Desktop and 390 px phone checks show no browser errors, with the phone
composer at the bottom and no horizontal overflow.
Catalog, HTTP and UI checks cover canonical, wire and explicit aliases,
unoffered models, unchanged storage and image capabilities. All 5,190 Rust
tests and 30 source/compiled UI check groups pass, with formatting, strict
Clippy and asset compiler boundary checks clean.

**Why:** attachment verification exposed a working session with raw model id
`mock-model` shown as “not available”, while the picker offered its canonical
`openai-compatible/mock-model` target. Selecting that canonical target removed
the warning. A usable model should not look unavailable because its saved id
uses a supported alias.

**What:** resolve the selected provider/model through the catalog when projecting
picker state. Keep genuinely unavailable selections explicit, and preserve the
model's attachment capability when resolving aliases.

**Where:** `src/server/models.rs`, session-list metadata and
`src/server/ui/assets/models.js`.

**Done when:** raw and canonical ids select the same offered model without a
spurious warning; a retired or unknown model still shows as unavailable. Cover
both cases in server and pure UI checks, then verify the initial mock session.

## 32. Keep side panels available on narrow screens

**Done:** explicit launchers open Sessions below 760 px and Run context below
1100 px in native modal drawers. They reuse the live panels and restore them
inline when the window grows. Escape, Close and backdrop dismissal return focus;
Tab wraps within the drawer, and background session/Stop shortcuts cannot act
through it. Opening the command palette closes the drawer first. Goal editing
and writing a message from Plan or Review return to the console before focusing
their controls. Long objectives and file paths wrap within the panel.

**Verified:** isolated desktop, tablet and phone checks at 1280, 900, 700, 390
and 320 px cover session filtering and switching, New agent, per-chat drafts,
unsaved goal editing, saving/cancelling, native modality and focus restoration,
resizing both panels back inline without duplicate nodes, and navigation to
Review and Plan. The open context updates from 1/4 to 3/4 todos during a live run;
the run completes after background shortcuts are pressed. A 700-character word
and a 164-character filename stay within a 295 px drawer body with no horizontal
overflow. The phone composer stays at the bottom, and no browser errors occur.
A successful goal response delayed by three seconds leaves focus and text in
the desktop composer when the user has already returned to typing.
All 5,190 Rust tests and 31 source/compiled UI check groups pass, with formatting,
strict Clippy and asset compiler boundary checks clean.

**Why:** SPEC §5.2 calls for drawers below 1100 px (Run context) and 760 px
(Sessions). The layout instead hid the context entirely except while editing a
goal, stacked the session list above tablet chats, and hid it on phones. Todos,
usage, changed files and session navigation need to stay reachable.

**What:** open the existing live panels in native modal drawers, with explicit
launchers, close and Escape actions, backdrop dismissal and focus restoration.
Keep form drafts and live updates in the same nodes. Restore inline panels when
the window grows, and close drawers when navigating to another session or view.

**Where:** `src/server/ui/assets/panels.js`, the shell and console wiring.

**Done when:** desktop, tablet and phone checks cover opening, keyboard focus,
closing, resizing, session changes, live updates and goal editing. The composer
stays at the bottom, background shortcuts cannot act through an open drawer,
and long context content stays inside the panel. Source and compiled UI checks
cover the panel availability and lifecycle policy.

## 33. Keep the approval inbox truthful while loading

**Done:** the inbox distinguishes checking, failed reads and confirmed emptiness,
keeps successfully loaded prompts, and offers Retry. Returning home refreshes
immediately. Slow identical reads are shared across polls; successful answers
invalidate older snapshots. Cards and first-seen ages belong to their run.

**Verified:** the isolated optimized browser run shows checking during an
eight-second read, which completes despite four-second polling. A partial
outage leaves the other agent's card usable; a full prompt outage and failed
agent-list reads show Retry at 390 px, even with no cards. The retry target is
44 px high and the page has no horizontal overflow. Both cards return after
recovery. Answering while snapshots wait removes only that prompt, and delayed
responses do not restore it. Confirmed emptiness returns after both answers.
No unexpected browser errors remain. Pure checks also cover out-of-order reads,
run-bound identities and ages, unknown runs, retries and concurrent answers.
A separate outage/recovery pass keeps the original prompt age (29 seconds on
reappearance) rather than resetting it to "now".
Formatting, strict Clippy, all 5,190 Rust tests and all 32 source/compiled UI
check groups pass, including the asset compiler boundary checks.

**Why:** Mission control draws pending counts before it fetches prompt bodies.
During that gap, or after a failed read, the inbox claimed "Nothing needs you".
Phone styles hid the empty list even when the board knew agents were waiting.
A snapshot fetched before an answer could also restore the answered card.

**What:** distinguish confirmed emptiness from loading and failed reads, offer
Retry, retain prompts from successful reads, and refresh immediately on returning
home. Coalesce identical in-flight reads so periodic polling cannot starve a
slow response. Invalidate pre-answer snapshots and key cards by session, run and
request so a new run cannot inherit an old answer callback or prompt age.

**Where:** `src/server/ui/assets/inbox.js`, Mission control wiring and styles.

**Done when:** source and compiled checks cover loading, failures, retries,
out-of-order snapshots, slow polling, concurrent answers and reused request ids.
The live browser shows loading and Retry on desktop and phone, recovers prompts
without losing other agents, and keeps answered cards gone after delayed reads.
