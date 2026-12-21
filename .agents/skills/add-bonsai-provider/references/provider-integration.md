# Integration checklist

## Map provider facts onto the catalog

- Start with the service's exact API base, endpoint path and auth scheme.
  Separate products with different credentials or endpoints, such as a
  usage-based API and a subscription. Check `origins`, `auth_header`,
  `api_key_env`, `model_env`, `base_url_env` and `default_token_counter`
  against a comparable entry. Verify the joined URL, including any version
  prefix, with a fixture.
- Use `discovery` for the listing format. Preserve the remote id on the
  wire. `models_dev_provider` selects enrichment for newly discovered
  models. A curated target can specify `metadata_model` when the models.dev
  namespace differs. Store explicit limits when the serving endpoint imposes
  them. Keep pins narrow and document their evidence.
- Check per-target transport and path overrides before changing connection
  defaults. Set reasoning options and the codec together. Explicit
  `reasoning_options = []` disables the reasoning UI. Exercise both an
  enabled value and the disabled case if offered.
- Check model-specific support for tool calls, streamed argument fragments,
  image input, usage, output limits and required reasoning echoes. Avoid
  assuming an entire family supports a field based on its name.

## When Rust needs to change

Trace `CatalogProviderFactory` in `src/provider/registry.rs` from connection
metadata to authorization, listing and streaming. The small factory list in
`default_registry()` provides specialized implementations. Only extend it
when a connection needs custom handling.

For a new transport, follow `TransportProtocol` in `src/model_catalog/spec.rs`
and `Protocol` in `src/provider/metadata.rs` through their conversions,
provider dispatch and transforms. Implement cancellation and typed
`ProviderError` handling. Preserve Retry-After, stream termination and usage
reporting. Reuse `src/provider/sse.rs` for server-sent events.

For a listing difference, check `DiscoveryKind` and the existing discovery
implementations first. Test valid, empty, malformed and unavailable responses
and the effect on cached availability. Retain the existing fallback policy
for the selected connection type.

## Regression evidence

Use inline Rust tests with local `wiremock` fixtures for HTTP behavior.
Exercise missing credentials, a resolved default model, endpoint selection,
a streamed tool call and a typed failure on changed paths. Verify that
unsupported efforts stay hidden and that old sessions still resolve.

Only enable `prompt_cache` for a supported backend. Check the transport's
request representation and the response event carrying cache usage.
Anthropic-compatible servers can report usage at message start or in
deltas. For OpenAI-style APIs, check the relevant prompt or input token
details. Preserve the transport default unless the selected
`prompt_cache_policy` has been verified. A request fixture checks encoding.
A real cache-hit claim needs authorized warm-request usage evidence from
the provider. Keep live requests out of CI.
