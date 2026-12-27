# Models

bonsai keeps model knowledge — context windows, output limits, pricing,
reasoning support — **outside the code**, in a layered model catalog. This
page covers where model metadata comes from, how a model is selected and
resolved, reasoning efforts, shortcuts, and cost accounting.

## The model catalog

Three layers, later patching earlier per field:

1. **Built-in** — `models/builtin/connections.toml` plus per-connection model
   TOMLs embedded in the binary (12 target files, ~150 model targets).
2. **User** — `$BONSAI_HOME/models/*.toml` and `$BONSAI_HOME/providers/*.toml`.
   bonsai scaffolds disabled `example-local.toml` starters.
3. **Project** — `.bonsai/models/` and `.bonsai/providers/`, git-trackable,
   active only in a [trusted workspace](security.md#workspace-trust).

Files are partial patches keyed by id, sorted by filename; a project entry
overrides fields of a user or built-in one.

### models.dev

Model facts are sourced from `https://models.dev/api.json`, cached at
`$BONSAI_HOME/cache/models-dev.json` with a one-hour TTL. The TUI serves the
cache immediately and refreshes stale metadata in the background. A failed
fetch or a response with zero usable models leaves the previous cache intact.
Bonsai skips malformed rows individually. A local `BONSAI_MODELS_DEV_PATH`
takes precedence over the default cache from the first request onward.

Merging: explicit TOML values win; models.dev backfills `output_limit`,
`context_window`, `pricing`, `features`, `reasoning_options`, and
`display_name`. Drift between an explicit TOML value and models.dev is warned
once per load unless the target sets `pinned = true`.

Env controls: `BONSAI_MODELS_DEV_URL` / `BONSAI_MODELS_DEV_PATH` (source
override), `BONSAI_DISABLE_MODELS_FETCH` (offline), and
`BONSAI_MODELS_DEV_TTL_SECS`.

### Live discovery

For endpoint connections (`openai-compatible`, `anthropic-compatible`,
LM Studio, Ollama), bonsai probes the server's model listing — including
native LM Studio (`/api/v1/models`, context length + display name) and Ollama
(`/api/tags` plus a bounded `/api/show` fan-out) APIs — and caches
availability under `$BONSAI_HOME/cache/live-models/<connection-id>.json`.

Where a server distinguishes them, discovery reports the **served** context
window, not the model card maximum: an LM Studio model loaded at 8k reports
8k, and an Ollama Modelfile `num_ctx` wins over the trained length in
`model_info`. Budgeting against the maximum silently truncates replies on a
server configured smaller.

### Local models

`/providers add` (or `/wizard`) walks a local or self-hosted endpoint through
four steps: server preset, model selection, metadata, review. Presets cover
LM Studio, Ollama, llama.cpp, vLLM, Unsloth, and the generic OpenAI- and
Anthropic-compatible kinds; a generic loopback URL is auto-detected on the
first fetch and upgraded to the native preset so metadata comes from the
server's own API. A fetch that fails leaves you on manual model entry instead
of dead-ending.

Two rules make re-running the wizard on an existing provider safe:

- **Re-fetching merges.** `/wizard <id>` (or `e` in `/providers`) re-reads the
  server but keeps the models already listed, their ticked state, and every
  value already typed; models the server no longer lists stay until you untick
  them. Newly discovered models are appended unticked, so pulling a model into
  the server never silently adds every installed model to the catalog.
- **Blank means unknown, not zero.** `context_window` blank falls back to the
  session's window and then to the provider default (120k); `output_limit`
  blank sends no explicit cap wherever the wire allows one. Both accept only
  what you type — a server-reported window fills a blank field but never
  overwrites one you set.

Saving writes `providers/<id>.toml` and `models/<id>.toml` under
`$BONSAI_HOME`. Creating a provider activates it; editing one leaves the active
model alone unless the edit dropped the model you were on.

## Capability evidence

Run `bonsai doctor` or select **Model declarations** in `/doctor`. The report
names the source of each positive claim for the selected model. `catalog`
means bundled or custom TOML, `models.dev` is cached metadata, `provider`
is discovery metadata, and `connection` is an adapter capability. `unknown`
means there is no positive declaration. This offline check makes no inference
request. The decoder can handle fragmented arguments even when a model's
support for sending them is unknown.

### What the tests cover

The [recovery matrix](eval.md#offline-qualification-matrix-256) starts with
`acceptance-model` and hands off to `handoff-model` on the same local
OpenAI-compatible endpoint. All eight scripted cases passed their graders,
including the expected failures. Neither name denotes a hosted model.

| Route or fixture | Measured offline | Bundled declarations only |
| --- | --- | --- |
| Local `acceptance-model` → `handoff-model` | Streamed tool calls in a single event, retained edit history, independent grading after switching models | No reasoning, vision, structured output or cache claim |
| Local `orchard/pear` doctor fixture | With just `tool-call`, streaming stays unknown. Adding `tool-streaming` changes only that declaration | Test TOML supplies reasoning, images, structured output and tool calls. The connection enables cache hints |
| OpenAI `gpt-5.6-terra` and Gemini `gemini-3.1-pro-preview-customtools` | Chat Completions tests reassemble fragmented tool fields, check image filtering and gate cache keys | Both targets declare reasoning, images, structured output and tools. Only the OpenAI connection enables cache hints |
| Anthropic `claude-sonnet-4-5` | Messages tests assemble tool JSON, read thinking deltas and check image filtering and cache breakpoints | Token budget and connection cache hints |
| Codex `gpt-5.6-terra` | Responses tests reassemble function arguments, check image filtering, reasoning effort and stable cache keys | Reasoning effort and connection cache hints |

Hosted rows describe transport fixtures. They do not measure a live model's
acceptance, accuracy or cache hit rate. Reproduce the transport checks with
`scripts/quick-test.sh provider::` and the declarations with
`scripts/quick-test.sh model_capabilities_distinguish`.

### When a capability is missing

| Capability | Fallback |
| --- | --- |
| Reasoning | Unsupported effort falls back to the default. Check the picker for available levels. |
| Vision | Use text or switch models if the client refuses an image. Transports strip unsupported image parts. |
| Structured output | Treat generated text as unvalidated and check its shape locally. A model's schema support is separate from the CLI's JSON report. |
| Prompt cache | No cache hit is assumed. The wire policy controls hints. Use returned usage to check reads. |
| Tool streaming | A tool call may arrive whole. The decoder collects fragments and the agent validates arguments before execution. Switch to a tool-capable model if calls are unavailable. |

In a model's `features`, declare `tool-streaming` separately from `tool-call`
only after testing the endpoint. Neither flag changes the wire format.
Keep connections on the existing transport when they pass its checks.
Consider a new transport only for a reproducible protocol incompatibility.

## Selecting a model

`/model` opens **Provider → Model → Reasoning → Context size**. In a narrow
window, the active list fills the picker and a breadcrumb shows the other
selections. Wider windows show the panes together. Move with `←`, `→` or `Tab`.
Type in the provider or model list to filter. The reasoning pane lists the
supported efforts and marks recommended and discouraged choices. The last pane
holds the model to a smaller [context size](context.md#context-size). The picker's data
is the resolved catalog: live-discovered models first, then the connection's
target list, then seed fallbacks.

The default provider is `opencode`. In headless mode, `--model <id>` and
`--effort <level>` override for one run without changing saved defaults; a
resumed session pins its stored provider/model/reasoning (see
[Sessions](sessions.md)).

### Per-mode models

The **coding** and **plan** modes each keep their own model selection —
`/model` (picker, typed selector, or letter shortcut) applies to whichever
mode is active when you run it. Plan on a strong reasoner while coding on a
fast implementer, and `Shift+Tab` flips both the persona and its model. In
detail:

- The composer meta line always names the active mode's model; while a run
  is in flight under the old persona it shows the pending switch
  (`Coding → Planning`) and the model changes when the run ends.
- Every run applies its persona's model **at dispatch** — queued messages,
  `/start` hand-offs, and phase advances all start on the target mode's
  model, never the one that happened to be live.
- The first time the modes diverge, the other mode keeps the model both
  were using — switching plan's model never silently drags coding along.
- Review and the built-in read-only lanes follow the current model; custom
  personas use the `model:` from their definition
  ([Agents and modes](agents.md#defining-your-own)).
- Provider-level switches (`/authorize`, the provider manager) re-link both
  modes to the new provider — per-mode entries are cleared rather than
  snapping back to the old provider on the next mode switch.
- Selections persist with the session store (`mode_models`, stored as
  `connection:model` selectors) and survive restarts.

### Reasoning efforts

The effort ladder is `minimal < low < medium < high < xhigh < max < ultra`,
plus `default`, `off`, `on`, and raw thinking-budget tokens where a model
supports them. Not every model supports every rung — the picker only offers
supported efforts. A clean check keeps your selected effort. Two
conditions can temporarily change it.

- **Escalation** — a verification-repair turn may step one rung *up*.
- **Retry downshift** — a length-truncated response may retry one rung
  *down*.

Internal read-only lanes (self-review and the built-in `explore`, `review`,
`research`, `security-review` subagents) cap effort at `medium` — downshift
only, never upgrade — so delegated sweeps stay cheap.

Each transport encodes effort differently (top-level `reasoning_effort`,
`reasoning: {effort}` envelopes, Anthropic thinking budgets or adaptive
thinking, GLM/Kimi thinking flags); the catalog's `reasoning_codec` per
connection picks the wire form, and bonsai never sends reasoning parameters
to models that reject them.

## Model shortcuts

In `/model`, focus the Reasoning pane for a model and press any single ASCII
letter to bind that letter to the selected **model + effort** pair. Pressing
a different letter on the same pair replaces the old binding.

- Switch with `/model f` or the bare shortcut command `/f`.
- Custom-agent frontmatter can use the same selector (`model: f`) — the agent
  follows whatever the letter currently points at, resolved live at
  invocation time.
- Bindings persist in the session store (`model_shortcuts`). Legacy
  cheap/fast/smart model roles migrate automatically to the letters
  `c`/`f`/`s`.

## Fallback chains

A subagent definition may name a `fallback_model` (+ `fallback_effort`): the
resolution order is persisted primary → backup → parent model. At runtime, a
*permanent* provider error (never a cancellation) activates the fallback and
resets the retry counter; failover is sticky for the rest of that delegated
run. See [Agents and modes](agents.md).

## Token counting and cost

Each connection declares a `default_token_counter`, used for context-pressure
estimation and compaction decisions (provider-reported usage remains the
billing source of truth):

| Counter | Mechanics | Confidence |
| --- | --- | --- |
| `tiktoken` | Local BPE — `o200k_base` for gpt-4o/4.1/4.5/5/o-series, else `cl100k_base` | high |
| `qwen3` | Embedded HuggingFace tokenizer (`models/tokenizers/qwen3/`) | high |
| `anthropic-count-tokens` | Real `count_tokens` API call; degrades to heuristic on failure | high |
| `heuristic` | `chars / 4` | low |

Image data URIs are redacted to `[image]` before counting so base64 doesn't
inflate estimates or falsely trigger compaction.

**Pricing** is per-model in micro-USD per million tokens, with distinct
`input`, `output`, `cache_read`, and `cache_write` rates. Cost is
cache-aware: fresh input = prompt − cache reads − cache writes, each class
priced at its own rate. The `/usage` dashboard and session
[cost budget](sessions.md#budgets) consume these figures; cost enforcement is
exact only while every contributing turn has known usage and pricing.

Providers with time-of-day billing declare shared recurring, half-open UTC
windows on the connection; each affected target declares its own peak rates.
The base `pricing` and `pricing_tiers` remain the off-peak schedule, while
`peak_pricing` and optional `peak_pricing_tiers` apply inside a window:

```toml
[[connections]]
id = "example"
# ... auth, transport, and endpoint fields ...
peak_pricing_windows_utc = [
  { start = "01:00", end = "04:00" },
  { start = "06:00", end = "10:00" },
]

[[targets]]
connection = "example"
model = "example/model"
pricing = { input_micros_per_million = 220000, output_micros_per_million = 660000 }
peak_pricing = { input_micros_per_million = 440000, output_micros_per_million = 1320000 }
```

Windows recur daily, use `HH:MM` UTC, include their start, and exclude their
end. A start later than the end wraps across midnight. A completed response is
priced using the start time of its final provider attempt, so a long stream
that crosses a boundary keeps the rate in effect when that attempt began.

## Prompt-cache shaping

Providers differ in how a stable prefix must be presented; the catalog
declares it per connection (`prompt_cache`, `prompt_cache_policy`), and the
agent shapes context accordingly:

- **Lane-scoped cache keys** — the conversation cache key is suffixed with a
  hash of the lane's system prompt, so the coding lane, plan lane, and
  subagents never collide on one cache route. The key persists with the
  session so a resume stays warm.
- **Anthropic breakpoints** — up to three `cache_control` markers: last tool
  definition, the byte-stable system-prompt head, and the newest (or rolling)
  history position.
- **Append-only project state** — connections with rolling-history caching
  (and Codex always) receive volatile project state appended to history
  rather than mutated in the system tail, keeping the cached prefix
  byte-stable.

See [Context management](context.md) for the agent-side half of this.

## Refreshing and maintaining the catalog

Startup logs warn about drift between explicit TOML and models.dev. The
built-in `provider-setup` [skill](skills.md) can write user-catalog entries
conversationally; `/providers` manages connections in the TUI.

## Where this lives in the code

| Concern | Location |
| --- | --- |
| Catalog load/merge, models.dev cache | `src/model_catalog/` (`mod.rs`, `io.rs`, `models_dev.rs`) |
| Connection/target specs | `src/model_catalog/spec.rs`, `models/builtin/` |
| Reasoning efforts & codecs | `src/provider/metadata.rs`, `src/provider/reasoning.rs` |
| Shortcuts & roles | `src/model_role.rs` |
| Resolution chains | `src/model_resolution/` |
| Token counting & pricing | `src/provider/token.rs` |
