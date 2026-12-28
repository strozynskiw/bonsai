---
name: verifier-web
description: Verify Bonsai web UI, server API, parallel agent and desktop changes against an isolated scratch project and a loopback mock model. Use for browser behavior, compiled assets and live integration checks.
---

# Verify web and desktop behavior

Run from the repository root with Rust, Git, Python 3 with sqlite3, Node 20+
and curl 7.76+ available. Use a fresh run for each independent scenario.
The web UI lives in `src/server/ui/assets/`. Cargo's `build.rs` optimizes
and embeds the assets, so rebuild after every change.

## Run the checks

```sh
driver=.agents/skills/verifier-web/web.sh
bash .agents/skills/verifier-web/checks/run.sh
bash .agents/skills/verifier-web/checks/compiled.sh
if [ -L target/web-verification/current ]; then "$driver" status; fi
"$driver" start
```

Keep the printed **one-time sign-in link** private. Open it in a browser
within about two minutes, exercise the changed flow and capture the observable
result. Check a narrow viewport when layout changes. For a fresh link,
`web.sh restart` cancels current work while preserving files and sessions.
Use `--no-build` with `start` only for an up-to-date binary. `--fast` and
`--release` select alternate profiles.

Compare the displayed state with the API and scratch checkout when relevant.

```sh
"$driver" api GET /sessions
"$driver" shell git status --short
"$driver" stop
```

The API helper reads the run token, requires a leading slash and returns a
nonzero status on transport or HTTP errors. The shell uses the run's isolated
environment. Always stop your own run, including after a failed check.
Keep existing runs owned by others intact.

`target/web-verification/current` links to the latest run. It holds
`project/` (a Git fixture with a pending change), `bonsai/` (state and
credentials), `web.log` and `mock.log`. Keep evidence local and redact
sensitive data before sharing results. Run `cargo test --locked server::`
for the server tests.

For a launcher change, run `cargo build --locked` and
`bash .agents/skills/verifier-web/checks/launcher.sh`. This smoke check uses
its own temporary copy of the launcher. It checks API failures, header
cleanup, environment isolation, restart and shutdown, then removes its run.

## Drive a turn through the API

For a fresh run, inspect `web.sh api GET /models` and verify the default
is `openai-compatible/mock-model`. Use the provider-qualified model ID for
explicit selection. A newly created session must be resumed before it accepts
a message. The example uses the configured default and a new scratch session.

```sh
driver=.agents/skills/verifier-web/web.sh
session=$("$driver" api POST /sessions '{"request_id":"create-1"}' |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["session_id"])')
"$driver" api POST "/sessions/$session/resume" '{"request_id":"resume-1"}'
"$driver" api POST "/sessions/$session/messages" '{"request_id":"inspect-1","text":"inspect files"}'
"$driver" api GET /sessions
```

An accepted message only starts the run. Once `working` is false, check
`web.sh api GET "/sessions/$session/export"` for two reads, grep, glob and
the final response. Use fresh request IDs for new operations. Stop the
run with `web.sh stop` when finished.

## The mock model

The text of the latest user message picks what the model does:

| Message contains | Model does | Use it to test |
| --- | --- | --- |
| `write notes.txt` (any `write <file.ext>`) | Calls the `write` tool on that file, then says "Done." | Permission prompts, edit cards, diffs, review, worktree landing |
| `plan` (Plan agent) | Drafts a two-phase plan using `plan_replace_draft` | Canvas, task toggles, Save, saved library and Start coding |
| Canvas selection comment | Revises the selected section or records a finding through plan tools | Exact selections, pending comments, stale revisions and finding links |
| `slow` | Streams 20 chunks over ~10 s | Streaming, Stop, the running state, reconnects |
| `burst` | Streams 1,500 tiny chunks at once | Event-stream load |
| `huge` | Answers with ~24 KB | Long chats: 60 turns are over the 1 MiB stream snapshot, so "Show earlier messages" appears |
| `showcase` | Reasoning, `git status --short`, then a formatted answer | Chat hierarchy, command output, code blocks and disclosure states |
| `markdown sample` | Streams a comparison table and Python and shell snippets | Column alignment, copy buttons, exact indentation and phone wrapping |
| `inspect files` / `inspect files slow` | Reads two files, then runs grep and glob. The slow variant pauses for 15 seconds between batches | Grouped reads, untrusted search results and keyboard focus as the group grows |
| `showcase long log` | Same showcase, with a Python command printing 60 lines | Terminal preview, lazy expansion and scroll navigation |
| `showcase stream log` | Prints 60 lines over nine seconds | Expanded output, keyboard focus and follow mode during live tool updates |
| `showcase resync log` | Prints 60 lines, pauses, then exceeds the SSE event limit | Open logs and keyboard focus across a natural snapshot resync |
| `showcase failed command` | Prints safe test text to stderr and exits 1 | Failed command styling, exit details and recorded duration |
| `activity showcase` | Background command, detached explorer, task output and a wait | Typed activity cards and read-only inspection, live and recorded |
| `progress showcase` | Updates todos, streams for 15 s, then resolves the list | Live Mission control progress, cancelled counts and absent verification |
| `ask checks` | Multi-select question with three choices | Preserve an unfinished answer between Mission control and chat |
| `ask format` | Single-select question with two choices | One click replies, Dismiss cancels |
| `edit showcase` | Creates `review-example.py` and `review-notes.md` using write or one patch when available | Eight-line chat preview, multiple files, safe source text and file-specific Review links |
| `wide edit showcase` | Includes a long identifier on line 2 of `review-example.py` | At 355 px, check that the identifier wraps without horizontal scrolling. Select line 2 to comment, then verify the editor opens on line 2 and the following return stays on line 3. |
| `split showcase` then a **Fix** saying `simplify return` on `calc.py` | Reads and edits the same file twice, with a review in between | Send a comment, follow the agent in chat and reopen the correct revision |
| **Reply** on that Fix with **Ask** and `Why does this work?` | Answers without changing the file | Inline response, View in chat, Resolve and Reopen |
| `failure showcase` | Completes a write, then returns a provider error; Retry reads the existing file and streams for six seconds | Sanitized errors, preserved completed work and drafts, terminal-only recovery and stale-history actions |
| `retry showcase` | Streams partial text/reasoning for 20 s, closes without a terminal frame, then recovers | Retried notice and safe withdrawal after navigation/reconnect; add a unique suffix for each scenario |
| `retry showcase backoff` | Same broken stream, followed by a 429 with a five-second Retry-After | Live retry status during navigation/reconnect, absence from saved and exported history |
| anything else | Answers "Mock reply: …" at once | Basic turns, titles, the session list |

The isolated catalog declares `mock-model` as image-capable and
`mock-text-model` as text-only. Attach, paste or drop a static PNG/JPEG/WebP:
the first model confirms the number of images received; the second refuses
image sending while keeping the draft. Inspect `mock-last-request.json` to
verify the actual user-role image part, then reload to check the thumbnail.

With autonomy set to Ask, a `write` waits on a permission prompt until
it is answered. That holds an agent busy for as long as needed, which is
the way to test parallel agents:
1. Start agent A with "write a.txt".
2. Start agent B with "write b.txt". B is placed in its own worktree,
   because A holds the checkout.
3. Answer the prompts, then Merge, Keep branch or Discard B from its
   Mission control card or the palette.
4. Check the result with `web.sh shell git status` and `web.sh shell ls`.

`mock.log` has one line per request: the last roles, whether `write` was
offered, and the reply. `mock-last-request.json` holds the whole last
request. Look there first when the model "does nothing".

bonsai adds its own user-role notes (runtime policy, harness guidance,
checkpoints, all marked "not a user request"). The mock skips them, and it
answers "Done." once a tool has run in the current turn.

## Trust and isolation

- `project/` links to `home/project/`. The scratch home bounds the search
  for parent instructions, including in workers. Put test instructions
  in the project or its scratch home so the enclosing checkout stays out
  of the mock requests.
- `start` trusts **only the scratch project, only in the run's own
  database** (one `permission_rules` row), then restarts. Worktree
  isolation, project skills and steering need a trusted Git workspace.
- `--untrusted` keeps the project restricted. Use it to test the fallbacks:
  agents wait for the checkout (`slot_busy`) instead of getting worktrees.
- The server and scratch shell run under `env -i`. It gets the run's `HOME` and
  `BONSAI_HOME`, keyring and dotenv are off, and the only provider is the
  mock. Never point a run at the user's `~/.bonsai`, never copy credentials
  into a run, and never trust a folder outside the run.

## Desktop app (GUI)

The desktop app (`desktop/`, Tauri 2) is a native window around the same
web UI. It starts its own `bonsai serve` per window through `BONSAI_BIN`.

```sh
.agents/skills/verifier-web/web.sh start
.agents/skills/verifier-web/web.sh desktop        # builds desktop/ in debug, opens it on the run's project
```

- The first build of `desktop/` takes several minutes. Later builds are
  incremental. Use `--no-build` when nothing in `desktop/` changed.
- Use native window controls to interact with the app and capture screenshots.
- UI logic is the same as in the browser, so verify most things in the
  browser pane and keep the desktop pass for native behaviour: windows, the
  folder dialog, notifications, the updater prompt.
- Drag files from Finder only in the app: the shell decides whether the page
  sees a native drag. An image on the composer attaches. A file dropped
  anywhere else does nothing.
- Only one server can own the scratch checkout. `web.sh desktop` stops the
  browser server and connects `web.sh api` to the app's server. Use
  `web.sh restart` to return to the browser. Switching stops active runs.
- Exports land in `home/Downloads` inside the run, which the app creates on
  the first export. Make that folder read-only to see a failed export.
- The app's log is `desktop.log` in the run. `web.sh stop` closes the app.
- Outside the skill, `scripts/desktop.sh dev` (= `cargo run -- ui`) is the
  developer loop, and `scripts/desktop.sh install [--from-ci]` installs the
  app with its private agent (`docs/desktop.md`). Both use the user's real home,
  so don't use them for verification, and only install when asked.

## Gotchas

- **Rebuild and restart after every asset edit.** `include_bytes!` means the
  running server serves the files it was built with. `web.sh start` builds;
  `web.sh restart` does not, so rebuild the matching profile with `--locked` first.
- **New asset file?** Cargo discovers JavaScript, CSS, HTML and SVG files in
  the assets directory. Imports must name literal `./*.js` modules; the build
  rejects missing or unreachable modules and excess compressed output. Import new modules from the `app.js` graph. Cargo bundles them into
  that entry and keeps the theme bootstrap separate. Run `checks/compiled.sh`
  to test the optimized modules and the bundler.
- **Browser dialogs block automation.** `window.confirm` and `alert` hang
  the pane's tools. Use the in-page dialog (`confirmInPage` in `landing.js`).
- **Keyboard shortcuts** (`j`, `k`, `g m`, `[`, `]`, ⌘K) only fire when focus
  is not in a text field. Press Escape first.
- **Notifications** are blocked in the pane. Test their logic with
  `checks/notify.mjs`, and their native form in the desktop app.
- **Ports change on every restart.** Always use the link the last
  `start`/`restart` printed.
- **Several agents at once:** `--agents N` (1–8; default 3) sets the pool
  size. Agents beyond it queue in the page (`agents_busy`).

## Live scenarios and appearance checks

For Mission Control, start a fresh trusted mock run with `web.sh start --agents 2`.
Run `node .agents/skills/verifier-web/checks/mission-control.cjs` with
Playwright available, optionally passing `--webkit`. It checks simultaneous
questions and permissions, switching views, queue removal and recorded timing.
Stop the isolated run afterward.

For inbox recovery, start a fresh trusted mock run. Run
`node .agents/skills/verifier-web/checks/workspace.cjs --supervision` with
Playwright and Chrome available. This answers a question, restores a reviewed
result, interrupts and resumes work, reconnects the mock provider with a
session-only test key and retries a failed run with a draft in the composer.
Stop the run afterward. Use a separate fresh run with `--desktop` in place
of `--supervision` to check project switching and model comparisons.

For a ten-agent load test, run `.agents/skills/verifier-web/web.sh ten --release`
with Playwright Core and its WebKit browser installed. Add `--no-build` for a
freshly built binary. Set `BONSAI_PLAYWRIGHT_MODULE` to the module path if
needed. The check starts and stops two isolated five-agent projects, relays
their summaries through a simulated desktop bridge, answers ten requests,
then interrupts and resumes one of ten active agents. Timings use a local mock.
Memory is summed server RSS and excludes WebKit and the desktop shell.

For a CSS-only cleanup, use the optional live [appearance checker](checks/visual.md).
It compares an explicit accepted stylesheet with the served stylesheet, saves
paired screenshots and a report, and rejects appearance changes. Keep the
normal source/compiled suite and functional live checks as well.

## Adding a check

Each `checks/<name>.mjs` imports modules from the assets directory (the
first argument, defaulting to this repository's) and asserts with
`node:assert/strict`. Only pure modules can be imported. Anything that
touches `document` belongs in a live run. Put new logic you want to check
in a pure module (`mission.js`, `palette.js`, `route.js` are the pattern),
then add a check. `checks/run.sh` picks up every `*.mjs` file.

## References

- `docs/server.md`: API, error codes, the parallel-agent rules.
- `docs/desktop.md`: the desktop app and its development loop.
- `ui-design/SPEC.md`: the product spec and the mockups in
  `ui-design/mockups/`.
- `ui-design/BACKLOG.md`: open tasks.
- `tests/server_preview.rs`: the Rust-level end-to-end test of `bonsai serve`.
  Copy its isolation env when adding one.
- `.agents/skills/verifier-tui/`: the same idea for the terminal UI.
