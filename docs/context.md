# Context management

bonsai treats the context window as a managed budget: cache-stable prefixes,
token estimation per provider family, continuous garbage collection,
graduated compaction, and default-on **task episodes** that turn earlier
work into short cards. Use `/episodes` to recall the original evidence
and `/ctx` to see and manage what fills the window.

## How context is assembled

The system message is: static persona prompt + a **project context** block +
optional operator suffix. Project context is split deliberately:

- **Cacheable prefix** — environment (cwd, platform, project type), steering
  files (`AGENTS.md` → `CLAUDE.md` → `.cursorrules`, nearest-first up the
  tree, 16 KiB cap each), the skills index, the subagents index, and the
  [repository map](language-intelligence.md#the-repository-map). All
  byte-stable across turns and restarts.
- **Volatile tail** — always introduced by the `## Volatile state` heading
  (providers split their cache breakpoint on it): git branch/status (with a
  run-start baseline separating pre-existing WIP from this run's changes),
  the stale-read advisory, and peer status.

Connections with rolling-history caching (and Codex always) instead receive
volatile state appended to history, keeping the entire prefix append-only.
[Memory](memory.md) is deliberately *not* in the system prompt — recalled
entries arrive as per-turn background data notes.

Tool cards, results, and persisted inspection evidence use UUID call identities.
A separate session snapshot preserves each call's original provider correlator,
independently of discarded context or archived episodes. Transports restore the
original provider ID on assistant calls and their results. OpenAI-compatible,
Anthropic, and opted-in Codex native payloads have immutable response UUIDs and a
session-owned store. Live rows and omitted originals retain those UUIDs when
context-control IDs change, so repeated answer text never selects another trace.
Opaque signatures and reasoning payloads remain unchanged. Unsigned compatible
requests still deduplicate repeated
wire IDs when the backend requires request-wide uniqueness.

## Token accounting

A per-model estimator drives context-pressure decisions (billing truth stays
with provider-reported usage): local tiktoken or Qwen tokenizers, the
Anthropic `count_tokens` or Z.AI tokenizer API, or a `chars/4` heuristic — each
tagged with a confidence. Counting and sending share the same prepared request,
including selected native history and resolved thinking settings. This applies
to preflight, compaction candidates, and hidden summaries. Remote counts have
a 30-second deadline, bounded response bodies, and cancellation support.

Local counts include native plaintext reasoning, with image and opaque payload
bytes redacted at their protocol fields. Opaque reasoning gets a conservative
allowance from the original measured completion or submitted output ceiling,
once per selected response. Missing evidence reserves a full context window;
ciphertext length is never treated as a hidden-token measurement. These
allowances have low confidence but still prevent an oversized request. A
successful remote count replaces the allowance. Ordinary over-budget rejection
uses high-confidence estimates. See
[Models](models.md#token-counting-and-cost).

GC and automatic compaction use the **input window** left after reserving
space for the response. The default profile reserves 25% of the full window,
up to 16,000 tokens. SMOL and Tiny reserve one eighth of the window, bounded to
512–2,000 tokens and capped at the window size.

| Setting | Default | SMOL and Tiny |
| --- | --- | --- |
| Continuous GC trigger (% of input window) | 75% | 70% |
| Automatic compaction trigger (% of input window) | 95% | 85% |
| Compaction target (% of full window) | 50% | 50% |

For example, with a 12,000-token window, SMOL reserves 1,500 tokens.
GC starts at 7,350 input tokens and automatic compaction at 8,925.
Both profiles aim for 6,000 tokens after compaction. The target can never
exceed the available input window.

## Continuous GC

Every turn, existing stubs are re-asserted and pinned rows restored —
byte-identically, so the provider prompt cache stays warm. Under pressure
(the GC trigger), a reclaim pass introduces new stubs for:

- **Superseded reads** — a later covering read, or an edit to the same path,
  makes the old read redundant (detected from typed read evidence, not tool
  names).
- **Old successful tool outputs** — bulky read/grep/glob/symbol_search/
  command outputs far from the tail.

Every rewrite must pay for itself: new stubs require ≥8,000 tokens or ≥8%
saved (rewriting history invalidates the provider cache, so small savings
are worse than nothing). Stubbed originals are restorable from `/ctx`.

**Read reuse.** A repeated read of unchanged content collapses to a compact
pointer (`[reused previous read]`) instead of resending bytes — but an
explicit re-request after that returns real bytes; reads are annotated, never
withheld. Guards watch for pathological loops: repeated identical
inspections, read storms on one target, repeated failed calls, and
implementation stalls. Read-only loop guards reject the offending call and
admit one explicit retry with a fresh budget; they do not terminate an
otherwise healthy autonomous run.

## Compaction

When the automatic trigger fires (or you run `/compact`), a graduated draft
is built:

- **Tier 1** — stub bulky tool outputs (superseded reads first, then oldest)
  until under target. No information leaves the session; originals restore
  from `/ctx`.
- **Tier 2** — only if tier 1 isn't enough: the oldest non-mandatory message
  groups are folded into a rolling summary (fixed headings: current goal,
  decisions, constraints, files touched, tool findings, open tasks, risks).
  A previous summary is *updated*, not re-summarized. This is the only tier
  that makes a hidden provider call; a deterministic fallback exists and can
  be forced.

Always protected: the system message, the last three message groups, the two
latest human user messages, and read-reuse pointer targets. Recalled memory
is named background data and cannot replace a human request in this protection
or anchor an episode boundary. Summaries carry a
trust guard marking them lossy reference data. Every compaction records a
telemetry event (tokens before/after, prefix hashes, cache impact) visible
in `/ctx`.

Hidden summary generation has a separate bounded output allowance. Before a
rewrite is committed, the actual candidate must save tokens and fit the input
window after reserving response headroom. The default policy can replace an
oversized generated summary with the deterministic fallback. A target below
the protected content is best-effort; a candidate that still exceeds the hard
window is rejected with guidance to inspect `/ctx` or use a larger window.
Repeated compaction updates the live summary and new omissions; the complete
originals are kept separately for restoration.

`/compact [preview] [target=<tokens>] [fallback|provider|deterministic]`
runs or previews one manually.

## Task episodes

Open **`/episodes`** to find earlier work in this session. Use the arrow keys
to select a task and Page Up or Page Down to scroll its details. For an
archived task, press **r** to draft a recall request. Edit the question
before sending it, for example “Recall episode #2. Which test exposed the
race?” Bonsai preserves an existing draft and never submits a request for you.

- **Active** means work is still in the live conversation. A distinct human
  request plus a `new_topic` title or plan change can close a task that has
  done substantive work. A `same_topic` correction renames it. A completed
  or cancelled todo list closes the task after the final answer, unless work
  reopens first. A long task can span several episodes.
- **Closed** means the boundary has been recorded. Closing does not itself
  shorten the prompt. A reset such as `/review` can discard unarchived work.
- **Evicted** means the original messages are archived. A short card stays
  in context with the goal, outcome and a way to retrieve evidence. A card
  can describe unfinished work. Ordinary topic changes need an estimated
  saving of 8,000 tokens or 8% of the prompt. Under pressure, Bonsai can
  archive several episodes together or split a large task while keeping
  its recent work live. Pinned messages and live cross-references can defer
  archival. Cancelling card generation leaves the original context intact.
- **Restored** means the episode is no longer eligible for automatic
  eviction. Use `/ctx` on an archive marker to put its original messages
  back in context. Resume also uses this status to protect inconsistent
  historical entries and labels repaired rows.

The **`recall` tool** retrieves one page of original evidence with
`{"episode":2}` or searches this session with `{"query":"race"}`. The
model receives historical data in an untrusted frame. Repeating an
unchanged page that is still visible returns a short reference, including
after resume. Inspect current files again before editing them.

Episodes are enabled by default. Set `BONSAI_EPISODES=0` to disable tracking,
the recall tool and episode persistence.

## Work modes

The work mode sets how much bonsai sends along with each request. Pick it in
`/settings`, or switch with `/smol`, `/tiny` and `/pure`. Typing the command
again, or adding `off`, goes back.

| Mode | Tools | First request without project rules | For |
| --- | --- | --- | --- |
| Full | all | about 3,000 tokens | most models |
| SMOL | `read`, `write`, `edit`, `bash`, `todowrite`, `set_session_title`, and `discover_tools` to load others such as `terminal` | about 1,800 tokens | small models |
| Tiny | `read`, `write`, `edit`, `bash` | under 800 tokens | very small models |
| Pure | none | about 150 tokens | conversation |

New sessions start in the mode you used last. Pure is the exception: it lasts
for one session, and `/pure off` returns to the mode you had before.

- **SMOL** keeps up to 2,048 characters from each steering file and lists user
  skills when available. It leaves out the repo map and the built-in skill,
  subagent and memory indices.
- **Tiny** sends a few sentences and the environment. It does not read steering
  files such as `AGENTS.md`, so put rules that matter in your message. The four
  tools have short descriptions, but they are the same tools: permissions, the
  sandbox and read-before-edit work as in the other modes.
  Tiny has only been compared with SMOL on DeepSeek Flash so far, not on a very
  small model.
- **Pure** sends no project context and no tools.

SMOL and Tiny change the coding agent only. Planning, review and custom agents
keep their own prompt and tools. Both use lower trigger percentages for GC and
automatic compaction while keeping the same
[compaction target](#token-accounting). Automatic summaries are deterministic,
and memory recall is off.

For one run, use `bonsai -p --mode tiny` or set `BONSAI_MODE`. Neither changes
the saved choice.

## `/ctx`

`/ctx` shows what the next request holds: how full the window is, how much is
left before automatic compaction, and one row per category, largest first. The
web app shows the same categories and numbers, because both read
`src/context_view/overview.rs`. Sizes are estimates, so the total is marked `~`.

Open a category to see its largest items. Tick the ones you don't need; the
footer says what that frees before you do it, as in "62% becomes 49%". Then:

| Key | Action | What it does |
| --- | --- | --- |
| `Space` | tick | choose items to act on together |
| `d` | leave out | skip the items in the next request only |
| `s` | shorten | send a short note instead of a tool's output |
| `p` | keep | never remove or shorten the items automatically |
| `r` | restore | put back messages that a summary replaced |
| `u` | undo | reverse the last change |
| `c` | compact now | replace older messages with a summary |

Nothing here deletes the saved chat. The header's context meter is the
always-visible summary; click it to open `/ctx`. `Tab` opens the technical
views: the ledger, the request as sent, and per-turn cache figures.

When cache reuse is low for two turns in a row, those views and
`bonsai -p /ctx` show the average read rate. In the browser or desktop app,
open **Context → Details**. The matching prefix measures shared request
bytes. The read rate counts input tokens served from cache. These figures
can differ.

Leaving out a tool row removes its complete call and result for the next
request, including reuse pointers that depend on those bytes.

### Context size

A model's context size is the most a request may hold. **Automatic** uses the
model's own window. A smaller size costs less per message and compacts sooner;
it never makes a window larger than the model's. Choose it in the last pane of
`/model`, with `/ctx size`, or directly:

```text
/ctx size 200k
/ctx size automatic
```

In the web app it is under **Effort** in the model picker, and on the
**Context size** row of the context panel. The choice is saved per model and
shared by the terminal and the web app. bonsai warns when a size would compact
the open chat at once, or when larger requests cost more. If the model's
maximum is unknown, only Automatic and a size of your own are offered. The
smallest size is 32k.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Preflight, thresholds, compaction | `src/agent/compaction/` (`mod`, `draft`, `gc`, `summary`) |
| Read evidence & reuse | `src/agent/read_persistence.rs`, `src/tool/read_evidence.rs` |
| Episodes | `src/episode.rs`, `src/agent/episodes/` |
| Project context block | `src/context.rs` |
| Estimators | `src/provider/token.rs` |
| Prepared request and native cost evidence | `src/provider/prepared.rs`, `src/provider/native_replay.rs` |
| Work modes | `src/work_mode.rs`, `src/tool/tiny.rs` |
| `/ctx` categories (terminal and web) | `src/context_view/overview.rs` |
| `/ctx` in the terminal | `src/tui/widgets/modal/context_overview.rs`; technical views in `context.rs` |
| Context size choices | `src/context_size.rs` |
