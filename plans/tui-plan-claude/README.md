# Bonsai TUI: play-test findings and improvement plan

Bonsai v0.8.0 at `fddf03a8`. I drove the real binary in tmux through `e2e/verifier.sh`. It ran against a scripted loopback provider with a disposable git repo. The scripts covered reasoning, todos, parallel reads and grep, an edit, bash, a failed command and edit, slow streaming and a 10k-word answer. I tried 200×50, 140×40, 120×12, 80×24 and 60×20. Screenshots are in [images/](images/).

A parallel review in [`../tui-review/`](../tui-review/README.md) appeared while I worked. It already covers these issues, so this plan only cross-references them:

- the hidden composer at ≤9 rows
- onboarding at 50×12
- `edited <path>` shown on a denied edit
- the scrollbar covering the last cell
- scroll anchoring on resize
- hidden files in `@` completion
- the tree-only sidebar taking chat width

Everything below is new.

## Fix status (2026-12-19)

| Item | Status |
| --- | --- |
| P0 #1 Shift+Tab loses the coding model | **Fixed.** Root cause: the per-mode entry is recorded as `openai-compatible:openai-compatible/mock-model`, and it did not resolve because the model is not in the catalog. `resolve_model_selection` now accepts a `connection:model`, bare or canonical, when the connection itself lists that model. Verified in the real binary. The startup default was left as is, because `e2e/cases/00_startup.sh` pins the warning in that exact setup. |
| P0 #2 typed keys dropped outside the composer | **Fixed.** Unbound printable keys refocus the composer and insert. `g`/`G`/`1`/`2` keep their bindings. |
| P0 #3 PgUp/PgDn dead in the composer | **Fixed.** They page the chat when the draft fits. The mouse wheel over a fitting composer scrolls the chat too. |
| P0 #4 mid-word wrap, `/help` columns run together | **Fixed.** Prose and table cells wrap at spaces. Selectable scroll bodies keep char wrap so clicks map exactly. `/help` has a 3-cell gutter, and each column clamps to its own end. |
| P1 #5 tool rows hide outcomes | **Not changed.** Existing tests deliberately keep failure details off the row, so this is a design decision to make, not a bug. |
| P1 #6 group mislabels | **Fixed.** Chained commands list every program. Failed, denied or interrupted reads and edits no longer count as `read`/`edited`. `todowrite` is classed as bookkeeping (the check looked for `todo_write`). |
| P1 #7 `failed` pill, repeated unfinished-work note | **Fixed.** The header says `incomplete`, and an identical note is not re-appended. |
| P1 #8 live working row | **Partly done.** The running footer shows `Ctrl+C stop` and the current phase (`Calling model`, `Running bash`), which was hidden whenever the composer was visible. A row inside the transcript is still open. |
| P2 markdown | **Fixed.** Checkboxes replace the bullet. Inline code is no longer bold. |
| P2 header priority | **Fixed.** Cost, cache and token details drop before the project and branch. |
| P2 `/perf` `n/a%` | **Fixed.** |
| P2 wizard indentation | **Fixed.** Hints, key/values and choices share one detail column. |
| tui-review §1 invisible submission | **Fixed.** Keys, paste and Enter are ignored while the last frame was too short to draw the composer. |
| tui-review §2 setup at 50×12 | **Fixed.** Compact steps pin the key hints, which break only between whole key/action pairs, and scroll the selected choice into view. Wrapped descriptions hang under their column. |
| tui-review §3 `edited` on denial | **Fixed** (see #6). |
| tui-review §4 scrollbar covers last cell | **Fixed.** Overflowing modal bodies reserve a one-cell gutter, shared by drawing, scroll limits and click mapping. |
| tui-review §6 hidden files in `@` | **Fixed.** The path index prunes hidden entries, matching the mention resolver. |
| tui-review §5 scroll anchoring on reflow | **Fixed** in `3d793252` (transcript anchors to the text being read). |
| P2 redesign items (#11–13) | Not done: redesign, not bugs. |

### Second pass (2026-12-19)

| Finding | Status |
| --- | --- |
| Answered question rows don't record the answer | **Fixed.** The row ends with `→ Careful`, `→ Fast (timed out)` or `→ pending`. |
| A question-only group is labelled `Inspect` (or `Recover` when cancelled) | **Fixed.** It is labelled `Ask`. |
| Edit detail repeats the diff as "Result after edit (changed regions)" | **Fixed.** The detail stops the result at that excerpt when a diff is shown. The model still receives the excerpt. |
| Jump-to-latest pill covers a chat row | **Fixed.** It sits in the transcript's bottom border. |
| Status line clips words mid-word (`sandb`) or leaves stubs (`b…`) | **Fixed.** Cut items end in `…`; items with under 3 cells left, and the separators before them, are dropped. |
| Composer placeholder clipped mid-word on narrow terminals | **Fixed.** It ends at a word with `…`. |
| Answer text does not stream; it appears all at once when the response ends | **Open: agent design.** `DeferredAssistantSink` (`src/agent/run_loop/coordinator.rs`) holds answer text until the agent decides whether to keep it (truncation, retries, pending questions, finalization). Thinking streams live. Streaming live would need retraction on every surface (the TUI already supports it; headless stdout cannot), so it is an agent-level change. |
| Context chip fill splits `ctx` at low usage | Left as is: deliberate gauge design. |
| Tool-detail header shows the raw `call_…` id | Left as is: useful for log correlation. |

## Verdict

**Performance is healthy. Spend the effort on correctness and readability.** In the release build:

| Probe | Result |
| --- | --- |
| Streaming a ~10k-word markdown answer | ~3% CPU (`top`, 1 s samples) |
| Resizing with a ~7k-row transcript | settled in <100 ms (3 resizes) |
| Keystroke to echo | ~45 ms, one sample, includes tmux polling |
| Idle | ~1% CPU (debug build) |
| First frame | ~1.7 s, including the verifier wrapper |

The per-item layout cache, viewport eviction and 1 s idle / 100 ms active redraw cadence (`src/tui/widgets/transcript/layout.rs`, `src/tui/run/event_loop.rs`) are doing their job.

## P0: bugs that break flow

### 1. Shift+Tab round trip loses the coding model
[before](images/07-demo-done.png) → [after](images/27-back-to-coding.png)

**Repro:** a fresh session with only `openai-compatible` authorized, which defaults to the unauthorized `opencode/qwen3.8-max`. Run `/model` and pick `mock-model`, which works. Press Shift+Tab: Planning shows `⚠ not authorized · qwen3.8-max`. Press Shift+Tab again: Coding is **also** back on `⚠ not authorized · qwen3.8-max`. The "Context window reduced…" notice fires again.

- This contradicts `docs/models.md` § Per-mode models, which says the other mode keeps the shared model the first time the modes diverge.
- Selecting from the Provider pane may be treated as a provider-level switch that clears the per-mode entries, without re-linking Planning.
- **Also:** startup should never pick an unauthorized connection when exactly one connection is authorized. Apply the same rule to Planning's default.
- **Test:** an e2e case that runs `/model` → S-Tab → S-Tab and asserts the meta line. Add a unit test on the `mode_models` transition.
- **Touchpoints:** `src/tui/run/commands.rs`, `src/tui/task.rs` (search `mode_model`/`per_mode`).

### 2. Keys typed while the transcript or plan has focus are silently dropped
After Tab or Shift+Tab moves focus, typing `now the fail case` + Enter did nothing. The text was lost. Only `d` is bound, and it opens a diff.

- **Fix:** in `map_transcript_key` / plan focus, treat an unmodified printable char that no binding claims as "focus the composer and insert". Do the same for Enter on a non-actionable row.
- **Touchpoint:** `src/tui/keymap/mod.rs` (`map_transcript_key`, `map_unfocused_key`).

### 3. PgUp/PgDn do nothing in the default state
The composer has focus at startup, and `map_composer_page` always returns `ComposerPage`, even when the draft does not overflow. The most common "scroll back" keys are dead until the user discovers Tab.

- **Fix:** fall through to transcript scrolling when the composer body fits. Keep the existing composer paging when it overflows. Update the test `page_up_down_in_composer_scroll_instead_of_transcript`, which currently pins the dead behavior for multiline drafts only.

### 4. Modal text wraps mid-word, and `/help` columns run together
[images/23-help.png](images/23-help.png)

`common.rs::wrap_line` breaks at the character width. `table.rs::wrapped_cell` documents "can never be cut mid-word" but delegates to it. Visible: `native te|rminal`, `context life|cycle`, `SMOL, san|dbox`.

- `/help` splits 50/50 with no gutter, so column 1's description runs straight into column 2's command (`…the session/remember`).
- **Fix:** word-aware wrapping with a hard-break fallback for single words longer than the width. Add a 2–3 cell gutter between help columns, or one column under ~160 cols. This affects every modal table that uses `wrapped_cell`, so add a buffer test.

## P1: trust in what the transcript says

### 5. Tool rows hide the outcome
[images/17-fail-after.png](images/17-fail-after.png), [images/10-scroll-tools.png](images/10-scroll-tools.png)

| Tool | Row shows today | Row should add |
| --- | --- | --- |
| failed `bash` | `✗ bash $ cat …; exit 3` | `exit 3 · No such file…` (first stderr line) |
| failed `edit` | `✗ edit src/nope.rs` | `not found` / `old_string not unique` |
| `bash` ok | the command only | `exit 0 · 7 lines` + a 2–3 line dimmed tail |
| `read` | the path | `11 lines` |
| `grep` | the pattern | `2 matches in 2 files` |
| small `edit` | `+1 -1` | an inline mini-diff (≤8 lines, collapsible) like the detail view |

Today every one of these needs Enter → modal. Source: `widgets/transcript/tool_card.rs`, `group_semantics.rs`.

### 6. Group headers mislabel the work
- **Phase label:** `Edit · 3 tools` covers edit + todowrite + bash. `Recover · 1 tool` is a lone failed `question`. Fix: use the label for the dominant or last action, or a neutral `3 tools` when the group is mixed.
- **Commands:** `cmds: ls` reduces `ls -la && git status && git diff --stat` to its first program. Fix: list every program (`ls, git`).
- **`todowrite` rows:** they add noise inside groups and duplicate the TODO sidebar. Fix: fold them into a single `todo: 3/4` chip.
- **`read 2 files` counts failed reads:** like the edit case covered in `tui-review` §3, only count successful calls (`group_semantics.rs::summarize_group`, around L108).

### 7. Run-end status is alarming and repetitive
When todos are left in progress, the header pill says **`#1 failed`** even though the turn finished its answer. Every later turn appends the same card: `Agent stopped with work still unfinished: 1 todo(s) in progress.`

**Fix:** say `incomplete`, not `failed`. Show the card once, updated in place, and link it to the TODO pane.

### 8. Make "working" visible where the user is looking
While streaming, the only cue is a 1-cell spinner on the meta line. The footer keeps saying `Enter send` ([images/16-fail.png](images/16-fail.png)).

**Fix:** add a live tail row in the transcript: `⠴ thinking · 12s · ↓1.2k tok · Esc interrupt`. This overlaps `tui-review` §3 on footer hints, so ship them together.

## P2: visual polish (keep the identity)

9. **Markdown**
   - Task lists render as `•   [x] tests pass`. Fix: render the `☑`/`☐` glyph in place of the bullet (`markdown.rs` `TaskListMarker`).
   - **Bold** and `inline code` get the same orange, so `**two**` and `` `Err` `` look identical. Fix: give inline code a subtle background or a distinct hue.
   - Thinking text uses full body contrast. Fix: dim or italicize it so it reads apart from the answer.
10. **Header priority at 80 cols** ([images/20-80x24.png](images/20-80x24.png))
    - At 80 cols the context chip keeps `cost n/a (unpriced model)` but truncates the branch to `⎇ …` and drops the project. At 60 cols both show again, so the priority is non-monotonic.
    - Fix: drop `cost n/a…` first, then cache and tokens, then the project and branch.
    - The chip paints usage as a background fill over its own text. At 3–6% that reads as a glitch (`▌tx 4%`), so use a separate mini-bar instead.
11. **Chrome budget at 80×24**
    - 8 of 24 rows are chrome: header, two transcript borders, a 4-row composer with an always-empty second line, and the meta line.
    - Fix: drop the transcript box and use one rule line. Start the composer at 1 row and grow it. This would give the chat ~3 more rows at 80×24.
12. **Permission prompt**
    - It floats mid-transcript and covers the text above the pending call ([images/16-fail.png](images/16-fail.png)).
    - Fix: dock it directly above the composer, the way the composer completion popup already docks. Keep `A/S/P/D/N`.
13. **Modals**
    - There is no backdrop dimming, so fragments of the panes behind leak at the edges (`│line │`).
    - The tool detail shows the raw `call_…` id and repeats the diff under "result" ([images/13-edit-detail.png](images/13-edit-detail.png)). Fix: hide the id behind a key and collapse the duplicate result.
14. **Small fixes**
    - Fix the `/perf` `read n/a%` formatting ([images/29-perf.png](images/29-perf.png)).
    - The "↓ Jump to latest" pill overlaps code mid-line. Combine this with `tui-review` §5's move to the frame.
    - In the wizard, align option indentation across steps (step 2 vs 3 differ by 8 cols).

## Performance work (optional, after P0–P1)

These are lower priority. The numbers above show no user-visible problem.

- **Streaming tail re-parse:** the last item is re-rendered in full (markdown parse + syntect) whenever it changes. That is O(n²) over one long answer. Cache the rendered lines of finalized blocks (everything before the last open paragraph or fence) and re-render only the open tail. This is required before raising the streaming frame rate.
- **Smoother streaming:** go to ~30 fps only while tokens are arriving, and keep 10 fps for spinners and 1 s idle. The ~3% CPU at 10 fps leaves headroom.
- **Startup:** split the 1.7 s into wrapper vs binary with `record_first_frame` telemetry. Profile catalog load, repo map and the path index.
- **Benchmark:** add a release-only "long answer stream" case to `tests/performance_baseline.rs` (CPU, bytes written, frame p95) so the cache can't regress silently.

## Suggested order

| PR | Contents | Size |
| --- | --- | --- |
| 1 | P0 #2 + #3 (keymap fall-through) + e2e | S |
| 2 | P0 #1 per-mode model regression + authorized-default rule | M |
| 3 | P0 #4 word-wrap + help gutter, buffer tests | S |
| 4 | P1 #5–#7 tool outcome rows, group labels, run-end wording (pairs with `tui-review` §3) | M–L |
| 5 | P1 #8 + `tui-review` §3 hints: live working row | S |
| 6 | P2 markdown, header priority, small fixes | S |
| 7 | P2 chrome slimming + docked permission prompt + modal backdrop: the actual redesign, screenshot-reviewed | L |
| 8 | Streaming-tail incremental render, then fps bump, with a perf baseline | M |

## Not covered
- No real provider, so no real latency or tokenizer behavior.
- My `question` tool mock used a wrong schema (`✗ question`), so the question modal is untested.
- No mouse testing; tmux can't easily send wheel events.
- Only the dark default theme.
- No screen-reader mode.
- All timings are single local samples with other builds running.
