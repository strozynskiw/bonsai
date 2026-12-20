# Context management

bonsai treats the context window as a managed budget: cache-stable prefixes,
token estimation per provider family, continuous garbage collection,
graduated compaction, and default-on **task episodes** that archive finished
work into compact, recallable cards. `/ctx` shows exactly where the window
is going and gives you manual control.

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
up to 16,000 tokens. SMOL reserves one eighth of the window, bounded to
512–2,000 tokens and capped at the window size.

| Setting | Default | SMOL |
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

Enabled by default; `BONSAI_EPISODES=0` is the emergency opt-out (zero
tracking, byte-identical disabled tool arrays, no persistence).

- The parent lane is partitioned into **episodes** — contiguous topic spans.
  Boundaries are deterministic, not classifier-based: `set_session_title`
  and `plan_replace_draft` carry an `episode_action` (`new_topic` closes the
  span at the last human message; `same_topic` renames in place), and hard
  resets (`/clear`, `/start`, `/review`) close unconditionally. Tiny spans
  never close — a `new_topic` on a span without real work just renames.
- A closed episode may be **evicted**: its messages are replaced wholesale
  by one compact `[Episode archived] #N "title"` card (≤1,600 chars) with
  recall instructions. Eviction is all-or-nothing per episode and batched
  (one wire mutation per pass), and only happens when the **rewrite
  economics** clear — ≥8,000 tokens or ≥8% saved, or the pressure batch
  resolves pressure by itself. A cancelled provider call leaves context
  untouched.
- The **`recall` tool** pages an archived episode's real messages and tool
  outputs back in (`{episode: N}`, cursor-paged) or searches the transcript
  and archives (`{query: …}`) — always inside an untrusted-data frame.
  Repeat recalls of an unchanged page collapse to a pointer. Restoring from
  `/ctx` re-splices originals; restored episodes are never re-evicted.
- `/episodes` shows the ledger; resume repairs any inconsistent episode
  state conservatively (demoted to non-evictable, archives preserved).

## Smol mode

`/smol` (or the Context row in `/settings`) switches to a compact profile
for small models. SMOL uses lower trigger percentages for GC and automatic
compaction while keeping the same [compaction target](#token-accounting).
Automatic summaries are deterministic and memory recall is off.

The base tool set includes `read`, `write`, `edit`, `bash`, `terminal`,
`todowrite` and `set_session_title`. The shorter system prompt keeps up to
2,048 characters from each steering file and lists user skills when available.
It omits the repo map and the built-in skill, subagent and memory indices.

`BONSAI_SMOL=on|off` overrides the saved choice for one process, which is
how headless runs and evals select it.

## `/ctx`

The context modal breaks the window down node by node with three views
(ledger / wire / turns): token counts, inclusion state, stub reasons,
compaction events, and episode reports, reconciled against actual provider
usage. Keys in the ledger view: `p` pin (never GC), `d` drop, `s` stub,
`r` restore, Enter/arrows expand. The header's context chip (fill bar +
percent) is the always-visible summary; click it to open `/ctx`.

Native reasoning and local opaque allowances have separate ledger entries on
their source assistant row. A framing/tokenizer delta explains differences
between local row allocations and the prepared request total. A previous count
is reused only when the actual request and native budget evidence match.

Dropping a tool row removes its complete call/result exchange for the next
request, including reuse pointers that depend on those bytes. The stored
transcript remains intact. Use `s` to shorten just one tool output while keeping
the exchange in context.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Preflight, thresholds, compaction | `src/agent/compaction/` (`mod`, `draft`, `gc`, `summary`) |
| Read evidence & reuse | `src/agent/read_persistence.rs`, `src/tool/read_evidence.rs` |
| Episodes | `src/episode.rs`, `src/agent/episodes/` |
| Project context block | `src/context.rs` |
| Estimators | `src/provider/token.rs` |
| Prepared request and native cost evidence | `src/provider/prepared.rs`, `src/provider/native_replay.rs` |
| Smol profile | `src/smol.rs`, `src/agent/controls/smol.rs` |
| `/ctx` report & modal | `src/context_view/`, `src/tui/widgets/modal/context.rs` |
