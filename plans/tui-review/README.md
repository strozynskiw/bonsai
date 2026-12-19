# Bonsai TUI review

**Fix what a developer can see before pressing Enter.** On a small terminal Bonsai allowed an invisible draft to be sent and an offscreen autonomy selection to move. At 80×24 it reported a file as edited while permission was pending and after a denial. These are the first three fixes I would ship.

[Browse 29 original screenshots and four layout sketches](index.html) · [Raw PNGs](images/) · [Timing samples](timings.csv)

The original TUI has a clear identity. Keep the growing bonsai, the muted Forest and Paper palettes, the leading `>` in pickers and the line-numbered diff. The most useful redesign is to give the current decision and the conversation more space. A developer should be able to tell what Enter will do, what changed and where they were reading.

## Delivery order

| Order | Work | Evidence | Ready when |
| --- | --- | --- | --- |
| 1 · First | Keep the composer visible or disable submission | [9 rows](images/invisible.png) · [10 rows](images/visible.png) · [sent](images/submitted.png) | No invisible send, queue or steer. A resize preserves the draft. |
| 2 · First | Keep the selected setup option and keys in view | [50×12](images/policy-small.png) · [after widening](images/policy-reveal.png) | All seven steps work with the keyboard at 50×12. |
| 3 · First | Show the actual approval and edit state | [waiting](images/approval.png) · [denied](images/denial.png) · [approved diff](images/diff-open.png) | No conflicting Enter instructions. A denied edit never counts as a change. |
| 4 · Next | Reserve the scrollbar column | [80×24](images/wrapped.png) · [80×46](images/uncovered.png) | Every character can be read and selected across a wrap. |
| 5 · Next | Preserve the reading position on reflow | [103 columns](images/scroll-a.png) · [104 columns](images/scroll-b.png) | The same passage stays visible across resizes. |
| 6 · Next | Suggest relevant project files | [@s](images/mention-s.png) · [hidden cache](images/perfhidden.png) | A hidden path cannot win completion for an attachment. |
| 7 · Polish | Adapt the original layout to the space available | [model](images/models.png) · [settings](images/settings-small.png) · [plan](images/plan-small.png) | Actions stay legible and chat keeps the available width when idle. |

## 1. Prevent invisible submissions

At 80×9, type `Explain @src/parser.rs`. There is no input field. Increase the height to 10 and the draft appears. Return to nine rows and press Enter. The session title changes to the prompt and the local provider responds. This also reproduced without the intermediate resize in the release build.

- Keep a borderless one-row composer when normal input will not fit. Reserve the cursor cell and scroll the line horizontally. Preserve the compact status header. When even that cannot fit, show a resize message and suspend composer input, submission and queue promotion. Preserve cancellation and exit.
- Use the same visibility decision for paint, key handling, paste and hit testing. Keep a draft, selection and attachments through 10 → 9 → 10. A modal must still own its own keys.
- **Test** at 8, 9, 10, 17 and 18 rows. Cover typing, bracketed paste, Enter, a queued message and Esc. Verify the provider request count alongside the screen. Extend [startup e2e](../../e2e/cases/00_startup.sh), which currently checks compact status.

Start in [layout](../../src/tui/layout.rs) (`show_input` switches at 10), [draw](../../src/tui/view.rs), [composer bindings](../../src/tui/keymap/mod.rs) and [input](../../src/tui/widgets/input.rs).

## 2. Make setup choices visible

On step 6, [balanced is selected](images/policy-default.png). Shrink to 50×12 and press Down once. The PNGs immediately before and after the key were byte-identical. Widening to 100×28 revealed `> auto-accept`. I moved back to `ask` before continuing. On step 2 the continuation row and key hints were also below the bottom edge.

- Reserve a short footer before measuring the body. Measure wrapped rows, scroll the selected choice into view, and show its consequence directly below it. Drop decorative space and the tree before hiding a choice. On extremely short screens, do not confirm a choice that cannot be displayed.
- After the guided flow, the [ready message and authorization warning](images/welcome-guide.png) disagree. If the selected model needs authorization, show `/authorize` and `/model` beside the prompt. Skipping setup already gives a useful [quick start](images/skip.png).
- **Test** all seven steps, every choice, skip, defer and resize mid-choice at 50×12, 64×16 and 80×24. Confirm the selected value matches the persisted value. Keep the existing trust and permission defaults.

Start in [onboarding](../../src/tui/widgets/modal/onboarding.rs). The hints are appended to a flowing paragraph and the wide layout centers using the unwrapped line count. Extend [case 36](../../e2e/cases/36_tui_polish.sh) beyond the initial skip affordance.

## 3. Make the outcome trustworthy

With `/autonomy ask`, inspect a file and request an edit. The modal asks to run a command, Enter approves once, the background footer says `Enter send`, and the group already says `edited src/parser.rs`. I denied with D and verified the file still contained `value.parse().ok()`. The group reported `0 ok / 1 failed · edited src/parser.rs`. I repeated the request, approved once with A, and verified the file and diff both showed `value.trim().parse().ok()`.

| Moment | Suggested wording |
| --- | --- |
| Awaiting an edit decision | `Allow this edit?  src/parser.rs` with the actual grant choices |
| Denied | `Edit denied · src/parser.rs` |
| Failed with no known change | `Edit failed · src/parser.rs` |
| Confirmed change | `Edited src/parser.rs · +1 −1` |

- A target path is an intention. Only report changes supported by a result or diff. Preserve partial changes on failure and distinguish denial from a command that ran and failed. Attribute decisions to the correct tool call. Use a typed action and call identity where available.
- Let the topmost dialog own the key legend. Hide underlying composer hints. Show `Enter queue` during work, and `Esc steer` only with pending input. Preserve the [draft through cancellation](images/interrupted.png). For a [focused edit group](images/diff-focus.png), advertise Enter to expand, then `d` on a child with a diff.
- **Test** pending, denied, approved, failed and mixed groups. Assert both the file bytes and the group text. Check that the modal shows only supported scopes. Keep the existing approval keys and policy.

The [group summary](../../src/tui/widgets/transcript/group_semantics.rs) adds edit/write paths from arguments even without a diff. The waiting checks in [tool cards](../../src/tui/widgets/transcript/tool_card.rs) and [activity state](../../src/tui/app/tool_activity.rs) handle shell and web tools. Check [prompt copy](../../src/tui/widgets/modal/prompt.rs), [decision keys](../../src/tui/keymap/modal.rs) and [footer hints](../../src/tui/widgets/input.rs) together.

## 4. Stop the scrollbar covering output

Create 14 rows with a two-digit row number, ` | `, then `0123456789` repeated 12 times. Ask the local provider to read that file. Focus the group, expand it and open the read tool. At 80×24, row 1 ends in `…456` and continues with `890…`. At 80×46 the same line ends in `…4567`. The data is intact. The scrollbar paints over the last content cell.

Use a separate one-cell gutter when the body overflows. Determine overflow at full width, then rewrap at the reduced width if needed. Share that content rect across rendering, scroll limits, keyboard paging, mouse selection and copy. A scrollable body should only wrap once.

**Test** the actual rendered buffer with and without a scrollbar, exact-fit rows, a long unbroken token, wide glyphs and combining marks. Concatenate visible row fragments and compare with the source. Check the last reachable line and copied text. Apply this to tool output and diff previews that share [the modal renderer](../../src/tui/widgets/modal/common.rs) and [detail views](../../src/tui/widgets/modal/detail.rs). Only the read-tool example was used to verify this failure.

## 5. Anchor the passage when width changes

With a 150-paragraph reply, scroll up 12 wheel ticks at 103×26. The first visible case is **124**. Resize to 104×26. It becomes **083**. Reversing the direction from a different position also pushed me to the end of the reply. The absolute wrapped-row offset represents different text after reflow.

- While reading history, save the item and an intra-item source position, such as a paragraph and grapheme offset. Restore that position after width, sidebar, plan or theme changes. An item index alone cannot locate a passage within one long answer. Preserve bottom-follow when already at the bottom.
- Put the jump-to-latest action on the frame or a reserved line, with the same clickable area. It currently covers part of case 132 in the [103-column capture](images/scroll-a.png).
- **Test** a single long reply and many short ones, both directions across 103/104, 80/120, a mode change, new output while scrolled up and Ctrl+End. Verify a known phrase remains visible and the unseen-message count survives.

Start in [transcript layout](../../src/tui/widgets/transcript/layout.rs) (`resolved_scroll`, `ensure`), [viewport and jump action](../../src/tui/widgets/transcript/mod.rs) and [scroll state](../../src/tui/app/reducer/scroll.rs).

## 6. Filter file suggestions before ranking

In a fresh Git fixture, bare `@` led with `.git/`. Typing `Compare @s` ranked `.git/hooks/sendemail-validate.sample` above `src/`. Tab inserted the hook. [Mention expansion](../../src/mention.rs) refuses hidden components. This is a misleading suggestion, with no evidence of file disclosure.

Prune hidden directories before descending into them in the [path index](../../src/tui/path_search.rs). Keep the resolver's checks at submission. Use the same eligibility rules for [completion](../../src/tui/completion.rs), keeping ignore rules, directory navigation and braced paths. Avoid reading every file to predict whether it is binary. If a manually entered path cannot be attached, tell the user which one and why.

**Test** a Git repo with hidden files, an ignored build tree, a visible `src/`, spaces and a watcher update. Verify that every offered file is eligible under the path rules. Measure cost before considering a different ranker.

## 7. A small redesign

1. **Give the conversation the empty sidebar.** At [103×26](images/width103.png) nine complete cases fit. At [104×26](images/width104.png) a tree-only TODO pane takes 34 columns, leaving 70 for chat and six cases. Keep the tree on welcome and via `/bonsai`. Once work starts, open the pane for real tasks or an explicit request. Preserve focus and reading position. At [64×18](images/plan-small.png), give the focused planning pane full width and keep a visible way to switch. Retain the [wide split](images/plan-wide.png).
2. **Make hints fit as whole actions.** At [80×24](images/models.png) model navigation is explained twice. At [64×16](images/models-compact.png) Esc is gone and the provider splits mid-word. Keep one short legend. At narrow widths, show the active list plus the selected provider/model in a breadcrumb. Keep `>` and aligned details. Drop the build tag and decorative labels before active permissions or cancel. Apply the same rule to [settings](images/settings-small.png). Preserve the full selected title in [sessions](images/sessions.png) and wrap at word boundaries.
3. **Keep the visual language.** Retain [theme preview](images/theme.png), symbol-plus-text states, diff line numbers and the existing keyboard map. Spend color on the current focus, decisions and changed lines. Avoid a new permanent toolbar. Verify Forest, Paper, high contrast, monochrome and reduced motion.

Touchpoints include [pane layout](../../src/tui/layout.rs), [models](../../src/tui/widgets/modal/model.rs), [settings](../../src/tui/widgets/modal/settings.rs) and [session rows](../../src/tui/widgets/modal/saved.rs).

## Performance check

One local release-binary sample at 120×34. Numbers are milliseconds from writing a key to observing matching PTY output, including the driver. They do not measure display paint time or model latency. Other compilation was running. The small differences are insufficient to establish a slowdown.

| Probe | Samples | Median | p95 |
| --- | ---: | ---: | ---: |
| Type into a short session | 36 | 1.08 | 23.42 |
| Type after a 150-paragraph reply | 36 | 1.71 | 31.30 |
| Open `@` in the small fixture | 40 | 1.25 | 2.99 |
| Add 20,000 files under a hidden directory | 40 | 1.93 | 2.98 |
| Remove that directory | 40 | 1.52 | 3.07 |

The letter probe sent a–z followed by a–j, waiting for the letter in output and pausing 65 ms per sample. The `@` probe used reduced motion and waited for `Tab to accept`, checked the popup in the emulator and cleared it between samples. Each condition discarded two warmups. [Raw samples](timings.csv) use the nearest-rank p95.

**Optimization order.** Prune unusable paths first. Repeat on an idle machine with a large visible repository. Profile startup indexing, repeated watcher rescans, fuzzy filtering, long modal scroll and repeated width changes separately. Test one long message and thousands of short items. Compare median and p95 input, bytes written and CPU in idle, streaming and modal states. Preserve the transcript's viewport cache. Only change sorting, invalidation or redraw cadence if profiling points there.

## Verification and scope

- **Surface.** Bonsai v0.8.0, macOS arm64, checkout at `fddf03a8` with existing unrelated changes. [Verifier](../../e2e/verifier.sh) in a real PTY, xterm.js 6.0 with Menlo. Screenshots are terminal captures. All except `skip` and `perfhidden` use the locked debug build (SHA-256 prefix `978b20a7b215`). Those two and the timing probes use the existing release binary (`3cafad89042e`).
- **Boundary.** Disposable Git project, isolated homes and database, scripted loopback provider. Dialogs, tool calls, file reads, denial, approved edit and diff were real. Assistant prose was scripted. No live sign-in, external provider, production data or real project edits were required. A code test command was declined. No full Rust test suite or assistive technology pass was run. The locked build succeeded with a macOS linker warning about the size of `__eh_frame`.
- **Also exercised.** Skip and guided setup, slash completion, provider search, model filtering, settings, theme preview, context, keys, review scope, paste chips, queue and cancel, new session and resume, plan tasks, wheel and keyboard scrolling. Ctrl+C preserved a separate live draft. Resume returned to the chosen session. The compact settings and model views need better legends.
- **Before shipping.** Add buffer-level assertions and real PTY cases to [e2e](../../e2e/README.md), especially [popup layout](../../e2e/cases/18_popup_layout.sh) and [setup](../../e2e/cases/36_tui_polish.sh). Exercise 50×12, 64×16, 80×9/10/24, 103/104×26 and 120×34. Run the repository Rust gates and the affected e2e cases. Repeat the setup → edit → verify → resume path without coaching in the [first-use pilot](https://github.com/strozynskiw/bonsai/issues/258). Track the first point of confusion and time to inspect a verified diff.

This review proposes changes. It leaves the application and its defaults untouched.
