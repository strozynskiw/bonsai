# Code cleanup, security and correctness audit

Reviewed 5 December 2026 against the working tree at `441afcc8`. The two security findings come from tracing production code. A rendering check confirmed the sidebar error. `cargo clippy --all-targets --all-features --locked -- -D warnings` passed. The linked regression tests are suggested checks for each change.

**Fix the background-task transcript first.** A command that prints a credential can put it into the TUI transcript even though Bonsai already masks the same text on its way to the model. For a small cleanup with immediate payoff, share the command-summary footer reader. For the largest deletion, retire the ID-only provider model-listing interface.

## Resolution

All nine findings are resolved in the cleanup commits `da6ec1cb` through `611cb18a`, merged into `master` by `706d8f07`. The findings below describe the reviewed snapshot.

| Finding | Implementation |
| --- | --- |
| 1 | Strip terminal controls, then redact assembled background output and completion details before TUI events and snapshot reconciliation. |
| 2 | Preserve disable-list read errors, defer MCP connections and probes, and expose the affected file in extension status and diagnostics. |
| 3 | Share terminal-width-aware wrapping with the plan checklist and use the sidebar's actual inner width for layout and scrolling. |
| 4 | Share one validated command-summary footer reader between agent truncation and TUI cards. |
| 5 | Remove the unused parent-node wrapper and its lint suppressions. |
| 6 | Remove ID-only listing from providers, factories, decorators and mocks. Factory availability retains discovery and reachability semantics. |
| 7 | Build one read-evidence snapshot for read-containing batches and share visible-interval collection. |
| 8 | Share the guarded session-claim query and bindings across pool and transaction execution. |
| 9 | Iterate mutable provider entries directly and remove the unreachable catalog fallback. |

### Verification

- Formatting and `cargo clippy --all-targets --all-features --locked -- -D warnings` passed.
- `cargo test --locked -- --test-threads=4` passed with 4,957 successful tests and six existing tests ignored. This includes the new redaction, unreadable-disable-list and sidebar-rendering regressions, plus provider discovery, read reuse, session claims, ACP, server and surface tests.
- `RUSTFLAGS='-D warnings' cargo build --release --locked` passed.
- The release-gating and language-acceptance mock eval suites passed all 14 tasks and their baselines.
- All 36 TUI checks passed across the full run and targeted retries. The persistent-toggle case also checks corrupt-list startup and the visible file error.

The default parallel Rust run hit the existing one-second server-budget test's timeout. That test passed in isolation and in the complete four-thread run. Three TUI cases initially exceeded their startup deadlines during concurrent builds and passed on retry. The TUI runner's lock-file path was also corrected so invoking `bash e2e/run.sh` from the repository root loads its lock helpers.

## Security and correctness

### 1. Redact background command output before it enters the TUI transcript

**High priority · confidentiality.** The background registry sends a copy of the accumulated shell tail with each output event. The TUI feeds it directly into `UiEvent::ToolOutput`, and the reducer stores the text in the tool activity or an orphan transcript row. The snapshot reconciliation path also copies the tail and finished-task detail. This gives credential-shaped text a path into the transcript captured for persistence. The agent already strips terminal controls and then redacts secrets when constructing the background note for the model. [Tail producer](../src/background.rs#L718-L740) · [Live events](../src/tui/run/event_loop/background.rs#L23-L63) · [Snapshot reconciliation](../src/tui/run/event_loop/background.rs#L80-L108) · [Transcript update](../src/tui/app/tool_activity.rs#L271-L285) · [Persistence capture](../src/tui/run/persistence.rs#L347-L362) · [Existing sanitization order](../src/agent/message_injection.rs#L539-L546)

Apply that text sanitization to the assembled tail and completion detail before exposing either to the TUI. Keep output counts and task versions based on the original stream. Extend the background-event and shutdown-snapshot tests with a synthetic credential and assert that both the displayed activity and the captured transcript contain the redaction marker. Cover a credential split across reads. [Background event tests](../src/tui/run/event_loop/tests.rs#L5077) · [Shutdown persistence test](../src/tui/run/event_loop/tests.rs#L5221)

### 2. Honor persisted MCP disables when a list cannot be read

**Medium priority · operator control.** The shared disable-list reader maps every I/O or UTF-8 error to an empty set. MCP unions the applicable lists, then attempts a connection to each enabled server whose name is absent. If the file containing a user's disable decision becomes unreadable, a previously parked, configured server can reconnect on startup. A missing optional list is the expected first-run case. [List reader](../src/resource/discovery.rs#L196-L205) · [Scope selection](../src/mcp/disabled.rs#L45-L57) · [Startup filter and connection](../src/mcp/mod.rs#L199-L242)

Give the MCP startup path a fallible read. Treat `NotFound` as empty. For other errors, report the affected file and defer connections whose disable status is unknown while allowing Bonsai itself to start. An unreadable global list matters even in an untrusted workspace. Extend the persisted-disable test with an unreadable-format fixture and a missing-file control. Assert the resulting status and whether a connection was attempted. [Existing MCP test](../src/mcp/tests.rs#L611)

### 3. Count the same terminal rows the todo sidebar displays

**Medium priority · UI correctness.** The sidebar wraps words by Unicode scalar count and leaves a long, unbroken word intact. Its scroll limit and active-item offset count those precomputed lines. Ratatui wraps them again for display, so a long path or wide text can occupy extra rows that the scroll calculations missed. The plan checklist already wraps by terminal columns and splits long words at grapheme boundaries. [Scroll limit](../src/tui/widgets/sidebar.rs#L46-L60) · [Active-item offset and todo layout](../src/tui/widgets/sidebar.rs#L147-L192) · [Sidebar wrapper](../src/tui/widgets/sidebar.rs#L372-L395) · [Plan wrapper](../src/tui/widgets/plan.rs#L625-L688)

An isolated Ratatui render with the sidebar wrapper confirmed the mismatch. In a 24-column, 4-row panel, a 26-character CJK word followed by a second item produced a calculated maximum scroll of 0. The second item was absent at that offset and visible at offset 3.

Use the plan's plain-text wrapping logic for both checklists. Calculate the sidebar text width from the actual inner width after the status prefix, including narrow panes, and preserve explicit newlines. Extend the scroll tests with a long path and wide text before the active item. Assert that the last row is reachable in the rendered buffer. [Sidebar scroll tests](../src/tui/widgets/sidebar.rs#L604-L666)

## Cleanup opportunities

### 4. Share the Bash command-summary footer reader

**Small · duplicate parser.** The agent's truncator and the TUI's tool card each search backwards for the footer marker and validate the same ordered fields, including optional signal, timeout and saved-output lines. They differ in what they return. The truncator needs the marker's byte offset to preserve the footer verbatim. The card needs the body after the marker. [Agent reader](../src/agent/run_loop_executor.rs#L1217-L1287) · [TUI reader](../src/tui/widgets/transcript/tool_card.rs#L982-L1054) · [Footer writer](../src/tool/bash/process.rs#L175-L213)

Expose one validated footer split alongside the Bash output format and delete the second field-order check. Keep truncation and card presentation in their callers. The SMOL compactor separately accepts a marker followed by a shorter footer, so changing its acceptance rules would be a behavior change. Run the existing tests for a preserved footer and a literal marker inside the final output. [Truncation test](../src/agent/run_loop_executor.rs#L1617) · [Tool-card test](../src/tui/widgets/transcript/tests/tool_cards.rs#L1463) · [SMOL compatibility case](../src/agent/tests/context.rs#L1701-L1723)

### 5. Delete the unused context-report parent builder

**Small · direct deletion.** `NodeBuildContext::parent` has no callers and carries its own dead-code suppression. The context ledger constructs parents through `ContextNode::parent` directly. Delete the unused 30-line wrapper and its lint attributes. The adjacent `leaf` method is in use. Compile all targets and run the existing context-ledger tests. [Unused wrapper](../src/context_view/types.rs#L723-L752) · [Direct parent construction](../src/context_view/mod.rs#L1187) · [Ledger test](../src/agent/tests/context.rs#L2068)

### 6. Retire the ID-only provider model-listing interface

**Medium · largest deletion.** Both `Provider` and `ProviderFactory` require `list_models`. Authorization and refresh call the richer factory method, `list_available_models`, which every production factory implements. The remaining ID-only calls are in tests, delegates and adapters. Across both traits, the tree contains 68 `async fn list_models` declarations or implementations, including an otherwise redundant OpenCode HTTP request and parser. [Provider trait](../src/provider/mod.rs#L1307) · [Factory trait and reachability](../src/provider/mod.rs#L1439-L1455) · [OpenCode implementation](../src/provider/opencode.rs#L1482-L1513) · [Authorization caller](../src/commands/authorize.rs#L281) · [Refresh caller](../src/commands/providers.rs#L387-L398)

Make availability the required factory operation and remove listing from streaming providers, recording wrappers and mocks. Tests interested in IDs can project them from the availability result. Preserve provider-specific reachability checks and the distinction between live discovery and offline seed fallback. Compile all targets to catch every mock, then run the provider and command suites. [Catalog dispatch](../src/provider/registry.rs#L152-L194) · [Live listing test](../src/provider/opencode.rs#L2936) · [Fallback test](../src/provider/anthropic.rs#L3785)

### 7. Build read evidence once per tool-call batch

**Medium · repeated work.** The coordinator calls the full-reuse and partial-read planners back to back. Each builds a fresh snapshot that walks message history, hashes message bodies and clones read evidence. Both planners then filter and sort visible intervals. The second snapshot is built even when the batch contains no reads. [Coordinator](../src/agent/run_loop/coordinator.rs#L866-L867) · [Snapshot builder](../src/agent/read_persistence.rs#L67-L138) · [Full reuse](../src/agent/compaction/draft.rs#L738-L780) · [Partial reuse](../src/agent/compaction/draft.rs#L845-L909)

Skip snapshot construction for batches without eligible reads and pass one borrowed snapshot to both decisions for the rest. Preserve the partial-read exception for repeated identical arguments, which gives a truncated read its continuation offset. Verify full coverage from adjacent reads, partial coverage and stale evidence. The redundant traversal is visible in source. Any latency estimate needs a long-session measurement. [Read-reuse tests](../src/agent/tests/read_dedup.rs#L808-L855) · [Stale evidence test](../src/agent/tests/read_dedup.rs#L1327)

### 8. Give session resume and switch one SQL claim operation

**Medium · duplicate storage policy.** Two methods duplicate the guarded `UPDATE sessions … RETURNING id` and its ten parameter bindings. Both enforce workspace ownership and heartbeat freshness, settle the previous active interval and optionally install the selected model. A change to this statement currently requires two edits. [Switch transaction](../src/storage/sessions.rs#L437-L489) · [Standalone claim](../src/storage/sessions.rs#L570-L624)

Extract the statement and bindings into a private operation usable with the caller's SQLite executor. Keep the switch inside its existing transaction so a later failure rolls back the claim along with the rest of the switch. The standalone resume path can still use the pool. Verify live-owner refusal, cross-project refusal, selection visibility and rollback. [Switch tests](../src/storage/tests.rs#L4929-L4970) · [Rollback test](../src/storage/tests.rs#L5080) · [Standalone claim tests](../src/storage/tests.rs#L5144-L5206)

### 9. Remove the unreachable fallback in provider-session normalization

**Small · dead branch and unnecessary allocation.** After inserting missing catalog entries, the normalizer clones every provider key into a vector and looks each one up again with `unwrap()`. Inside the catalog-match arm it also handles an absent catalog, although the lookup helper has already returned early in that case. Iterate over mutable entries directly and bind the catalog with its matching connection. The *outer* metadata fallback still serves sessions without a catalog match. [Normalizer](../src/session/normalize.rs#L94-L139) · [Lookup precondition](../src/session/normalize.rs#L186-L194)

Check a catalog connection, a metadata-only provider and a saved custom provider. Preserve URL normalization, the current model's saved reasoning and environment-selected model behavior. [Persistence test](../src/session/persistence.rs#L1187) · [Environment override test](../src/session/normalize.rs#L341)

## Relationship to existing work

The November audit records the completed TUI event-loop split, provider stream-state changes and release-profile work. The current 0.8.0 milestone includes a transcript layout-cache memory check. The sidebar finding above concerns row counting and has a separate regression test. The read-evidence finding can be measured alongside the open long-session context research. [November audit](https://github.com/strozynskiw/bonsai/blob/441afcc8/docs/code-audit-2026-11.md) · [0.8.0 milestone](https://github.com/strozynskiw/bonsai/milestone/11) · [Layout-cache issue](https://github.com/strozynskiw/bonsai/issues/249) · [Context research](https://github.com/strozynskiw/bonsai/issues/248)
