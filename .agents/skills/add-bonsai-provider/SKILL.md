---
name: add-bonsai-provider
description: Add or update a bundled Bonsai connection, including authentication, model discovery, and transport support. Use refresh-models for lineup or pricing changes alone and provider-setup for personal configuration.
---

# Add or update a bundled provider

Search `models/builtin/connections.toml`, the target files, and `src/provider/`
by id, URL, environment variable and model name. Preserve existing ids and
session compatibility unless the request explicitly calls for a migration.
Check the relevant GitHub issue and milestone.

Verify the endpoint, authentication, documented tool support, model ids,
reasoning parameters and usage fields against current official sources.
Distinguish a live listing from evidence that a specific parameter works.
Never put credentials in examples, command arguments, output or fixtures.

## Choose the integration

- For `openai-chat`, `anthropic-messages` or a genuinely compatible
  `codex-responses` endpoint, start with a `[[connections]]` block in
  `models/builtin/connections.toml`. Copy the closest connection and check
  fields against `ConnectionSpec` in `src/model_catalog/spec.rs`.
  `ProviderRegistry::from_catalog` supplies the factory. Check the existing
  transport, discovery and auth options before adding Rust code.
- Add curated `[[targets]]` in `models/builtin/<id>.toml`. Register a **new
  target file** in `BUILTIN_TARGETS` in `src/model_catalog/mod.rs` so it ships
  in the binary. Ensure the default resolves and the remote id matches the
  service. Check the offline lineup as well as live discovery.
- For a genuinely missing wire format or discovery behavior, follow the
  [integration checklist](references/provider-integration.md). Extend the
  shared implementation at the narrowest point that expresses the difference.

Update relevant help, provider documentation, `.env.example` and tests.
Use `/providers list`, `/authorize` and `/model` for interactive checks.
Live requests require authorization and may incur costs. Use offline
fixtures for normal verification and report any untested live behavior.

## Verify the change

Run `cargo fmt --all`, `cargo test --locked model_catalog` and
`cargo test --locked provider::`. Check assertions covering target counts,
defaults, routes and capabilities. Run `cargo test --locked` and
`cargo clippy --locked --all-targets --all-features -- -D warnings` before
handoff. For shared request or streaming changes, also run
`cargo build --release --locked`.
