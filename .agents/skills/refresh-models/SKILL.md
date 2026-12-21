---
name: refresh-models
description: Audit and update Bonsai's bundled model lineups, limits, pricing and reasoning settings against models.dev and cached provider listings. Optionally scope the audit to one existing connection id.
---

# Refresh bundled models

Use this workflow for `models/builtin/*.toml`. For a new provider integration
see `add-bonsai-provider`. For personal overrides use `provider-setup`.

## Establish the sources

Run the read-only audit from the repository root with Python 3.11 or newer.

```sh
python3 .agents/skills/refresh-models/audit.py --help
python3 .agents/skills/refresh-models/audit.py codex --fetch
python3 .agents/skills/refresh-models/audit.py --source /path/to/models-dev.json
```

Replace `codex` with a catalog file stem, or omit it to audit all bundled
lineups. Choose one metadata source. `--fetch` requires a fresh public
models.dev response. `--source` uses a local snapshot without network access.
With neither flag, the script accepts a cache up to 24 hours old, then tries
the network and reports any fallback to older data.

The audit reads the live listings in `$BONSAI_HOME/cache/live-models/`
(default home `~/.bonsai`). For a reproducible offline check, point
`BONSAI_HOME` at a fixture directory and use `--source`. A listing older
than five minutes, malformed, missing or from a different cache version
cannot establish current availability. `--fetch` refreshes metadata only.
`bonsai model-catalog refresh` contacts **all authorized providers** and
updates the runtime caches. Use it only within the requested scope.

Exit 0 means no unexplained discrepancies in the data checked. Exit 1 means
findings to investigate. Exit 2 means invalid inputs or unavailable metadata.
Report unverified coverage separately. Avoid retiring models on missing
evidence or interpreting one account's access as the provider's full lineup.

## Interpret discrepancies

- Match by connection, catalog model id, `remote_model` and `metadata_model`.
  Live ids determine availability. The models.dev row supplies missing
  metadata. Explicit TOML takes precedence in the bundled catalog.
  Check the provider's current documentation before changing an intentional
  limit, price tier, reasoning codec or default.
- For a missing row, check namespace aliases first. For example, OpenCode Go
  uses the `opencode-go` block while Zen uses `opencode`. A gateway and a
  direct API may expose the same id with different costs or limits.
- For a lineup gap, distinguish an unmapped served model from a stale mapping
  after a target was added. Keep intentional exclusions scoped to their file
  with a `# not-shipped: <remote-id> — reason` comment. Review discovery-first
  services such as OpenRouter separately.
- Prices are micro-USD per million tokens. Check both cache rates and any
  tier thresholds. Compare explicit tables as a whole. A context tier
  applying above N tokens begins at `minimum_input_tokens = N + 1`.
- Follow the target family's existing protocol and reasoning codec. Check
  whether off is allowed and whether the endpoint accepts effort, budget
  tokens or a toggle. `reasoning_options = []` explicitly disables the UI.
  Preserve documented output clamps, beta-gated windows and gateway overrides.
- Prefer narrow `pinned_fields` (for example `["context-window", "pricing"]`)
  over `pinned = true` for specific, evidenced differences. Record the reason
  next to each pin. A pin suppresses drift warnings without changing precedence.

## Verify

Rerun the same audit with comparable sources. Check `src/model_catalog/tests.rs`
for affected lineup, resolution and count assertions. Ensure new target files
are embedded through `BUILTIN_TARGETS` in `src/model_catalog/mod.rs`.

```sh
python3 -B .agents/skills/refresh-models/test_audit.py
cargo test --locked model_catalog
cargo test --locked provider::
cargo test --locked model_resolution
```

Check exit status and the number of matching tests. When picker behavior
changes, use the isolated `verifier-tui` workflow to inspect `/model`. Its
dead mock endpoint can demonstrate offline behavior. Use fresh provider
listings separately to substantiate live availability.
