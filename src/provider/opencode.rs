use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::{Context, Result};
use async_openai::types::chat::{
    ChatCompletionRequestMessage, ChatCompletionTool, ChatCompletionTools,
    CreateChatCompletionRequestArgs,
};
use async_trait::async_trait;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::model_catalog::{AvailableModel, LiveModelAvailability, RunTarget};
use crate::output::SharedSink;
use crate::provider::openai_catalog::{available_models_from_response, normalize_openai_base_url};
use crate::provider::reasoning::ReasoningCodec;
use crate::provider::think_tags::ThinkTagSplitter;
use crate::provider::transform;
use crate::provider::{
    NO_PARAMETERS, NO_REASONING, Protocol, Provider, ProviderCapabilities, ProviderFactory,
    ProviderMetadata, ProviderRequestDiagnostics, ProviderRequestPreview, StreamedResponse,
    TokenCounterKind, WireField, sse, streaming, tool_calls, usage, wire_sections_from_body,
};
use crate::session::ProviderSession;
use crate::util::tool_args::normalize_tool_call_arguments_json;

pub static OPENCODE_METADATA: LazyLock<ProviderMetadata> = LazyLock::new(|| {
    ProviderMetadata::new(
        "opencode",
        "OpenCode Go",
        "qwen3.8-max",
        "https://opencode.ai/zen/go/v1",
        Protocol::OpenAiChat,
        // IMPORTANT CACHE INVARIANT: the zen backends cache prompts server-side
        // (usage frames report cache_read tokens for qwen and GLM alike —
        // 1.69M cache-read tokens were measured live with this flag OFF).
        // Do not remove this capability: it activates Bonsai's stable cache key,
        // while the Chat Completions wire policy keeps mutable project state
        // after stable history. Keeping that state inside the system head made
        // 20 of 91 turns re-tokenize 40k+ prompts from byte 0.
        // The Go gateway's DeepSeek adapter additionally requires `reasoning_content`
        // on assistant history when tools are present — see
        // [`ensure_native_reasoning_content`].
        ProviderCapabilities::new(NO_REASONING, NO_PARAMETERS)
            .with_prompt_cache()
            .with_reasoning_content_echo(),
    )
    .with_env_vars(
        Some("OPENCODE_API_KEY"),
        Some("OPENCODE_MODEL"),
        Some("OPENCODE_BASE_URL"),
    )
    .with_seed_models(&["qwen3.8-max", "glm-5.2"])
    .with_endpoint_path("chat/completions")
    .with_context_window(128_000)
    .with_token_counter(TokenCounterKind::Qwen3)
});

pub struct OpenCodeFactory;

#[async_trait]
impl ProviderFactory for OpenCodeFactory {
    fn metadata(&self) -> &ProviderMetadata {
        &OPENCODE_METADATA
    }

    async fn list_available_models(
        &self,
        session: &ProviderSession,
    ) -> Result<LiveModelAvailability> {
        fetch_opencode_model_catalog(session).await
    }
}

async fn fetch_opencode_model_catalog(session: &ProviderSession) -> Result<LiveModelAvailability> {
    let base_url = if session.base_url.trim().is_empty() {
        OPENCODE_METADATA.default_base_url.as_ref()
    } else {
        session.base_url.trim().trim_end_matches('/')
    };
    let endpoint = format!("{base_url}/models");
    let response = crate::provider::http_client()
        .get(endpoint)
        .bearer_auth(&session.api_key)
        .header("Accept", "application/json")
        .send()
        .await
        .context("Failed to fetch OpenCode models")?;
    if !response.status().is_success() {
        return Err(sse::error_from_response(response).await.into());
    }
    let value: Value = response
        .json()
        .await
        .context("Failed to parse OpenCode /models response")?;
    let mut models = opencode_catalog_from_response(&value);
    models.sort_by(|left, right| left.remote_model_id.cmp(&right.remote_model_id));
    if models.is_empty() {
        models = OPENCODE_METADATA
            .seed_model_list()
            .into_iter()
            .map(AvailableModel::remote)
            .collect();
    }
    Ok(LiveModelAvailability {
        models,
        ..LiveModelAvailability::default()
    })
}

fn opencode_catalog_from_response(value: &Value) -> Vec<AvailableModel> {
    available_models_from_response(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiKeyPolicy {
    Required,
    Optional,
}

pub struct OpenAiCompatibleProvider {
    provider_id: String,
    http: reqwest::Client,
    model: String,
    base_url: String,
    api_key: String,
    auth_header: Option<Box<str>>,
    endpoint_path: String,
    output_limit: Option<u32>,
    reasoning: crate::provider::ReasoningSelection,
    reasoning_escalation: Option<crate::provider::ReasoningSelection>,
    reasoning_codec: ReasoningCodec,
    api_key_policy: ApiKeyPolicy,
    /// When the backend supports OpenAI automatic prompt caching, a
    /// conversation-stable `prompt_cache_key` is sent to keep the warm prefix
    /// pinned across turns. Off for backends we have not verified accept the
    /// field (e.g. local servers), so it is never sent there. Sent suffixed
    /// with a fingerprint of the system head
    /// ([`crate::provider::lane_scoped_cache_key`]) so one conversation's
    /// prompt lanes don't collide on one cache route.
    supports_prompt_cache: bool,
    /// Whether assistant tool-call messages must carry a `reasoning_content`
    /// field. Off for every backend we have not verified wants it, since the
    /// field is not part of the Chat Completions schema.
    echoes_reasoning_content: bool,
    /// Whether a terminal usage frame is accepted as the end of a stream that
    /// never sent a `finish_reason`. Off everywhere else, so a truncated stream
    /// still fails loudly instead of returning a cut-off turn as complete.
    usage_frame_is_stream_terminal: bool,
    /// Connection/model-selected placement of volatile project state. The
    /// default preserves every compatible provider's historic wire body;
    /// OpenCode opts into rolling append-only history explicitly.
    prompt_cache_policy: crate::model_catalog::PromptCachePolicy,
    /// Whether the active model accepts image content parts. When false,
    /// image parts are downgraded to a text placeholder before serialization
    /// so an image already in history cannot 400 every later turn.
    supports_vision: bool,
    prompt_cache_key: String,
    /// Chat Completions backends whose sticky cache route is an HTTP header
    /// set it here. Its presence normally suppresses the body
    /// `prompt_cache_key`; TokenHub's explicit policy sends both.
    prompt_cache_header: Option<Box<str>>,
    last_request_diagnostics: std::sync::Mutex<Option<ProviderRequestDiagnostics>>,
    tool_call_identities: crate::provider::ToolCallIdentityStore,
    tool_call_scope: String,
    native_replay: crate::provider::NativeReplayStore,
    native_replay_scope: String,
}

impl OpenAiCompatibleProvider {
    fn chat_request(
        &self,
        serialized_body: Vec<u8>,
    ) -> crate::provider::ProviderResult<reqwest::RequestBuilder> {
        let request = self
            .http
            .post(self.chat_completions_url())
            .header("Content-Type", "application/json")
            .body(serialized_body);
        let mut builder =
            super::auth::with_openai_key(request, &self.api_key, self.auth_header.as_deref())?;
        // OpenCode Go requires a stable conversation identifier for routing and
        // prompt-cache affinity. The persisted cache key remains stable across
        // provider rebuilds and session resumes, unlike a per-request UUID.
        if self.provider_id == OPENCODE_METADATA.id.as_ref() {
            builder = builder.header("x-opencode-session", &self.prompt_cache_key);
        }
        if let Some(header) = &self.prompt_cache_header {
            let header =
                reqwest::header::HeaderName::from_bytes(header.as_bytes()).map_err(|error| {
                    crate::provider::ProviderFailure::transport(format!(
                        "invalid prompt-cache header `{header}`: {error}"
                    ))
                })?;
            builder = builder.header(header, &self.prompt_cache_key);
        }
        Ok(builder)
    }

    fn capture_calls(
        &self,
        tool_call_accumulator: tool_calls::ChatToolCallAccumulator,
        replay: &mut crate::provider::ChatNativeReplay,
    ) -> Vec<crate::provider::ToolCall> {
        let accumulated_tool_calls = tool_call_accumulator.into_tool_calls_with_extra_content();

        accumulated_tool_calls
            .into_iter()
            .map(|mut tool_call| {
                self.tool_call_identities.assign_calls(
                    &self.tool_call_scope,
                    std::slice::from_mut(&mut tool_call.call),
                );
                if let Some(extra_content) = tool_call.extra_content {
                    replay.tool_functions.insert(
                        tool_call.call.id.clone(),
                        crate::provider::NativeToolFunction {
                            name: tool_call.call.name.clone(),
                            arguments: tool_call.call.arguments.clone(),
                        },
                    );
                    replay
                        .tool_extra_content
                        .insert(tool_call.call.id.clone(), extra_content);
                }
                tool_call.call
            })
            .collect()
    }

    fn finish_chat(
        &self,
        mut state: ChatStreamState,
        interrupted: bool,
        sink: &SharedSink,
        context: &crate::provider::ProviderRequestContext,
        output_ceiling_tokens: Option<u64>,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.validate_chat_terminal(&state, interrupted)?;
        let reasoning_tail =
            streaming::finish_text_stream(Some(&mut state.splitter), &mut state.content, sink);
        state.reasoning_chars = state
            .reasoning_chars
            .saturating_add(reasoning_tail.chars().count());
        state.reasoning_for_replay.push_str(&reasoning_tail);
        let mut payload = crate::provider::ChatNativeReplay::default();
        let tool_calls = self.capture_calls(state.tool_call_accumulator, &mut payload);
        let finish_reason = state.finish_reason;
        if let Some(response_id) = &context.response_id
            && !interrupted
            && !matches!(
                finish_reason,
                Some(
                    crate::provider::FinishReason::Length
                        | crate::provider::FinishReason::GenerationBudget
                )
            )
        {
            if self.echoes_reasoning_content
                && (state.saw_native_reasoning_text || !state.reasoning_for_replay.is_empty())
            {
                payload.reasoning_content = Some(state.reasoning_for_replay);
            }
            if self.reasoning_codec == ReasoningCodec::MistralChatCompletions
                && state.saw_mistral_structured_content
            {
                payload.content_parts = Some(state.mistral_content_parts);
            }
            if self.reasoning_codec == ReasoningCodec::OpenRouter
                && state.saw_openrouter_reasoning_details
            {
                payload.reasoning_details = Some(state.openrouter_reasoning_details);
            }
            payload.legacy_reasoning = state.openrouter_legacy_reasoning;
            if payload != crate::provider::ChatNativeReplay::default() {
                payload.budget_evidence = Some(crate::provider::NativeBudgetEvidence {
                    output_tokens: state.reported_output_tokens,
                    output_ceiling_tokens,
                });
                self.native_replay
                    .insert(crate::provider::NativeReplayRecord {
                        response_id: response_id.clone(),
                        provider_scope: self.native_replay_scope.clone(),
                        payload: crate::provider::NativeReplayPayload::OpenAiChat(payload),
                    })?;
            }
        }
        let terminal = chat_terminal(interrupted, finish_reason, !tool_calls.is_empty());
        Ok(StreamedResponse {
            content: state.content,
            tool_calls,
            terminal,
            usage: state.token_usage,
            reasoning_chars: state.reasoning_chars,
        })
    }

    fn validate_chat_terminal(
        &self,
        state: &ChatStreamState,
        interrupted: bool,
    ) -> crate::provider::ProviderResult<()> {
        // A non-cancelled stream that never delivered a finish_reason broke
        // mid-response (connection drop at a frame boundary). Surface it as a
        // retryable transport error instead of returning the partial as a clean
        // success — an empty partial would otherwise end the whole agent run as
        // "completed" with nothing.
        //
        // `usage_frame_is_stream_terminal` backends are the sole exception, and
        // it is a per-backend opt-in rather than a global weakening: OpenCode
        // Zen's OpenAI- and Anthropic-upstream adapters (every gpt-5.x,
        // claude-opus-4-8) stream a complete answer and then close without ever
        // sending a finish_reason or `[DONE]` — their last frames are
        // `{"choices":[],"usage":{…}}` and a cost frame. Requiring finish_reason
        // there rejected complete turns. Everywhere else a missing finish_reason
        // still fails, and even on those backends a genuinely truncated stream
        // fails, because usage only arrives once the upstream finished
        // generating.
        let terminal_seen = state.finish_reason.is_some()
            || (self.usage_frame_is_stream_terminal && state.token_usage.is_some());
        if !interrupted && !terminal_seen {
            return Err(crate::provider::ProviderFailure::transport(
                "OpenAI-compatible stream ended before a terminal finish_reason",
            ));
        }

        Ok(())
    }
}
impl OpenAiCompatibleProvider {
    #[cfg(test)]
    pub(crate) fn with_test_http_client(mut self) -> Self {
        self.http = reqwest::Client::new();
        self
    }
    pub(super) fn with_auth_header(mut self, name: Option<Box<str>>) -> Self {
        self.auth_header = name;
        self
    }

    pub(crate) fn with_api_key_policy(
        provider_id: impl Into<String>,
        session: &ProviderSession,
        target: &RunTarget,
        api_key_policy: ApiKeyPolicy,
        capabilities: ProviderCapabilities,
    ) -> Self {
        let api_key = session.api_key.clone();
        let base_url = normalized_base_url_for_policy(&target.base_url, api_key_policy);
        let supports_prompt_cache =
            capabilities.supports_prompt_cache || is_official_openai_api_base_url(&base_url);
        let model = target.remote_model_id.to_string();
        let provider_id = provider_id.into();
        let endpoint_path = target
            .endpoint_path
            .as_deref()
            .unwrap_or("chat/completions")
            .to_string();
        let tool_call_scope = crate::provider::tool_call_scope(
            "openai-chat",
            &provider_id,
            &base_url,
            &endpoint_path,
        );
        // Native traces are model/codec-specific protocol data. A shared field
        // name does not establish replay compatibility with another model.
        let native_replay_scope = crate::provider::tool_call_scope(
            "openai-chat-native",
            &tool_call_scope,
            &model,
            &format!("{:?}", target.reasoning_codec),
        );

        Self {
            provider_id,
            http: crate::provider::http_client(),
            model,
            base_url,
            api_key,
            auth_header: None,
            endpoint_path,
            output_limit: target.output_limit,
            reasoning: target.reasoning,
            reasoning_escalation: target.reasoning_escalation,
            reasoning_codec: target.reasoning_codec,
            api_key_policy,
            supports_prompt_cache,
            echoes_reasoning_content: capabilities.echoes_reasoning_content,
            usage_frame_is_stream_terminal: capabilities.usage_frame_is_stream_terminal,
            prompt_cache_policy: target.prompt_cache_policy,
            // The target carries the per-model catalog feature; the
            // capabilities flag keeps known-vision providers working when the
            // catalog has no row.
            supports_vision: target.supports_vision || capabilities.supports_vision,
            prompt_cache_key: crate::provider::new_conversation_cache_key(),
            prompt_cache_header: target.prompt_cache_header.clone(),
            last_request_diagnostics: std::sync::Mutex::new(None),
            tool_call_identities: crate::provider::ToolCallIdentityStore::default(),
            tool_call_scope,
            native_replay: crate::provider::NativeReplayStore::default(),
            native_replay_scope,
        }
    }

    fn ensure_authorized(&self) -> Result<()> {
        if self.api_key_policy == ApiKeyPolicy::Required && self.api_key.trim().is_empty() {
            anyhow::bail!(
                "{} is not authorized. Run /authorize {}.",
                self.provider_id,
                self.provider_id
            );
        }
        if self.base_url.trim().is_empty() {
            anyhow::bail!("{} has no base URL configured", self.provider_id);
        }
        if self.model.trim().is_empty() {
            anyhow::bail!("{} has no model configured", self.provider_id);
        }
        Ok(())
    }

    #[cfg(test)]
    fn reasoning_payload(&self) -> Option<Value> {
        self.reasoning_codec.encode_json(self.reasoning)
    }

    fn chat_completions_url(&self) -> String {
        crate::provider::transform::endpoint_url(&self.base_url, &self.endpoint_path)
    }

    #[cfg(test)]
    fn request_body(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
    ) -> Result<Value> {
        self.request_body_with_reasoning(messages, tools, self.reasoning)
    }

    #[cfg(test)]
    async fn chat_stream_for_replay_test(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        response_id: &crate::provider::ResponseId,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.chat_stream_with_context(
            messages,
            tools,
            crate::provider::ProviderRequestOptions::default(),
            &crate::provider::ProviderRequestContext {
                assistant_response_ids: None,
                response_id: Some(response_id.clone()),
            },
            cancellation_token,
            sink,
        )
        .await
    }

    #[cfg(test)]
    fn replay_body_for_test(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        response_ids: &[crate::provider::ResponseId],
    ) -> Result<Value> {
        self.request_body_with_context(
            messages,
            tools,
            self.reasoning,
            &crate::provider::ProviderRequestContext {
                assistant_response_ids: Some(response_ids.iter().cloned().map(Some).collect()),
                response_id: None,
            },
        )
    }

    #[cfg(test)]
    fn request_body_with_reasoning(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        reasoning: crate::provider::ReasoningSelection,
    ) -> Result<Value> {
        self.request_body_with_context(
            messages,
            tools,
            reasoning,
            &crate::provider::ProviderRequestContext::default(),
        )
    }

    pub(crate) fn eval_preparation(&self) -> Result<PortableChatPreparation> {
        if self.reasoning != crate::provider::ReasoningSelection::Off
            || self.echoes_reasoning_content
        {
            anyhow::bail!("stream capture requires reasoning off and no native history");
        }
        Ok(PortableChatPreparation {
            model: self.model.clone(),
            output_limit: self.output_limit,
            reasoning_codec: self.reasoning_codec,
            prompt_cache_policy: self.prompt_cache_policy,
            supports_prompt_cache: self.supports_prompt_cache,
            supports_vision: self.supports_vision,
            echoes_reasoning_content: false,
            prompt_cache_header: self.prompt_cache_header.clone(),
            prompt_cache_key: String::new(),
            tool_call_scope: self.tool_call_scope.clone(),
            native_replay_scope: self.native_replay_scope.clone(),
            tool_call_identities: Default::default(),
            native_replay: Default::default(),
        })
    }

    fn request_body_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        reasoning: crate::provider::ReasoningSelection,
        context: &crate::provider::ProviderRequestContext,
    ) -> Result<Value> {
        self.preparation().body(messages, tools, reasoning, context)
    }

    fn preparation(&self) -> PortableChatPreparation {
        PortableChatPreparation {
            model: self.model.clone(),
            output_limit: self.output_limit,
            reasoning_codec: self.reasoning_codec,
            prompt_cache_policy: self.prompt_cache_policy,
            supports_prompt_cache: self.supports_prompt_cache,
            supports_vision: self.supports_vision,
            echoes_reasoning_content: self.echoes_reasoning_content,
            prompt_cache_header: self.prompt_cache_header.clone(),
            prompt_cache_key: self.prompt_cache_key.clone(),
            tool_call_scope: self.tool_call_scope.clone(),
            native_replay_scope: self.native_replay_scope.clone(),
            tool_call_identities: self.tool_call_identities.clone(),
            native_replay: self.native_replay.clone(),
        }
    }
}

/// Credential-free, pure Chat Completions request preparation used by eval replay.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PortableChatPreparation {
    model: String,
    output_limit: Option<u32>,
    reasoning_codec: ReasoningCodec,
    prompt_cache_policy: crate::model_catalog::PromptCachePolicy,
    supports_prompt_cache: bool,
    supports_vision: bool,
    echoes_reasoning_content: bool,
    prompt_cache_header: Option<Box<str>>,
    #[serde(skip)]
    pub(crate) prompt_cache_key: String,
    pub(crate) tool_call_scope: String,
    native_replay_scope: String,
    #[serde(skip)]
    pub(crate) tool_call_identities: crate::provider::ToolCallIdentityStore,
    #[serde(skip)]
    native_replay: crate::provider::NativeReplayStore,
}

impl PortableChatPreparation {
    pub(crate) fn validate_portable(&self) -> Result<()> {
        anyhow::ensure!(
            !self.echoes_reasoning_content,
            "native replay history is unsupported"
        );
        anyhow::ensure!(!self.model.is_empty(), "missing fixture model");
        Ok(())
    }
    pub(crate) fn cache_strategy(&self) -> crate::provider::ProjectStateCacheStrategy {
        if self.prompt_cache_policy.uses_append_only_project_state() {
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory
        } else {
            crate::provider::ProjectStateCacheStrategy::MutableSystemTail
        }
    }

    pub(crate) fn prepare(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
    ) -> crate::provider::ProviderResult<crate::provider::PreparedProviderRequest> {
        if options
            .reasoning
            .is_some_and(|value| value != crate::provider::ReasoningSelection::Off)
        {
            return Err(crate::provider::ProviderFailure::configuration(
                "portable stream fixtures require reasoning off",
            ));
        }
        context.validate_assistant_count(
            messages
                .iter()
                .filter(|message| matches!(message, ChatCompletionRequestMessage::Assistant(_)))
                .count(),
        )?;
        Ok(crate::provider::PreparedProviderRequest {
            protocol: Some(Protocol::OpenAiChat),
            body: self
                .body(
                    messages,
                    tools,
                    crate::provider::ReasoningSelection::Off,
                    context,
                )
                .map_err(|_| {
                    crate::provider::ProviderFailure::configuration(
                        "portable request preparation failed",
                    )
                })?,
            reasoning: crate::provider::ReasoningSelection::Off,
            native_budget: Vec::new(),
            count_endpoint: None,
            count_auth_header: None,
        })
    }

    pub(crate) fn body(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        reasoning: crate::provider::ReasoningSelection,
        context: &crate::provider::ProviderRequestContext,
    ) -> Result<Value> {
        let mut request_builder = CreateChatCompletionRequestArgs::default();
        // IMPORTANT CACHE COMPATIBILITY: automatic Chat Completions caching
        // needs each previous request to remain a literal prefix, so OpenCode's
        // verified rolling-history policy preserves immutable snapshots in
        // place. Every other compatible provider retains its historic
        // latest-state-at-end body unless its connection/model opts in. Do not
        // globalize the OpenCode choice.
        let project_state_layout = if self.prompt_cache_policy.uses_append_only_project_state() {
            transform::ProjectStateWireLayout::AppendOnly
        } else {
            transform::ProjectStateWireLayout::LatestAtEnd
        };
        let contiguous = transform::restore_tool_result_contiguity(messages);
        let staged =
            transform::messages_for_project_state_layout(contiguous.as_ref(), project_state_layout);
        // Strict OpenAI-compatible chat templates (Qwen3 and other Jinja
        // templates) reject a `system` message anywhere but index 0. Bonsai
        // injects trusted harness notes (e.g. the self-review nudge) mid-stream
        // as system messages, so fold any non-leading system turn into the user
        // stream before it hits the wire. Leaves the leading system prompt — and
        // therefore the cache prefix — byte-stable.
        let demoted = transform::demote_non_leading_system_messages(staged.as_ref());
        // Image safety net (wire-only and deterministic, so cache prefixes
        // stay byte-stable): a text-only model rejects `image_url` parts with
        // a 400 (DeepSeek: "unknown variant image_url, expected text"), and a
        // media type outside the supported set (e.g. `image/svg+xml` from
        // reading an SVG) 400s even vision models (OpenAI: "The image data
        // you provided does not represent a valid image"). Images already in
        // history (model switch, resumed session) would otherwise wedge every
        // later turn.
        let request_messages =
            transform::sanitize_image_parts_for_wire(demoted.as_ref(), self.supports_vision);

        request_builder
            .model(&self.model)
            .messages(request_messages.as_ref())
            .stream(true);

        if !tools.is_empty() {
            let wrapped_tools: Vec<ChatCompletionTools> = tools
                .iter()
                .map(|tool| ChatCompletionTools::Function(tool.clone()))
                .collect();
            request_builder.tools(wrapped_tools);
        }

        let request = request_builder
            .build()
            .context("Failed to build chat completion request")?;

        let mut body = serde_json::to_value(&request)?;
        self.project_replay(&mut body, context)?;
        // Ask for a final usage chunk; servers that don't support it ignore it.
        body["stream_options"] = serde_json::json!({ "include_usage": true });
        self.apply_cache_policy(&mut body, request_messages.as_ref());
        if let Some(output_limit) = self.output_limit {
            let field = if self.reasoning_codec == ReasoningCodec::OpenAiChatCompletions {
                "max_completion_tokens"
            } else {
                "max_tokens"
            };
            body[field] = serde_json::json!(output_limit);
        }
        self.reasoning_codec
            .apply_chat_completions_fields(&mut body, reasoning);
        if self.reasoning_codec == ReasoningCodec::OpenAiChatCompletions && !tools.is_empty() {
            body["parallel_tool_calls"] = serde_json::json!(true);
        }
        Ok(body)
    }

    fn project_replay(
        &self,
        body: &mut Value,
        context: &crate::provider::ProviderRequestContext,
    ) -> Result<()> {
        normalize_request_tool_call_arguments(body);
        self.native_replay
            .project_chat_request(&self.native_replay_scope, context, body)?;
        if self.echoes_reasoning_content {
            ensure_native_reasoning_content(
                body,
                self.reasoning_codec,
                self.model.to_ascii_lowercase().contains("deepseek"),
            );
        }
        // Replay state uses canonical Bonsai IDs. Restore the original provider
        // correlators only after attaching its opaque metadata.
        let identity_ids = self
            .tool_call_identities
            .project_request(&self.tool_call_scope, body);
        dedupe_request_tool_call_ids(body);
        self.tool_call_identities
            .project_reuse_references(body, &identity_ids);
        Ok(())
    }

    fn apply_cache_policy(
        &self,
        body: &mut Value,
        request_messages: &[ChatCompletionRequestMessage],
    ) {
        // IMPORTANT CACHE INVARIANT: pin the warm prefix to one backend across
        // turns. Do not remove or derive this key from mutable project state.
        // The transport policy emits a byte-stable first system message, so
        // hashing it keeps plan-mode and coding-mode turns on separate cache
        // routes. Only verified backends receive the field, so strict servers
        // never see it.
        if self.supports_prompt_cache
            && self.prompt_cache_policy.emits_body_key()
            && (self.prompt_cache_header.is_none()
                || self.prompt_cache_policy.emits_body_key_with_header())
        {
            let lane = request_messages
                .first()
                .and_then(|message| serde_json::to_value(message).ok())
                .filter(|value| value.get("role").and_then(Value::as_str) == Some("system"))
                .and_then(|value| transform::content_to_text(value.get("content")))
                .unwrap_or_default();
            body["prompt_cache_key"] = serde_json::json!(crate::provider::lane_scoped_cache_key(
                &self.prompt_cache_key,
                &lane
            ));
        }
        if self.prompt_cache_policy.uses_openrouter_anthropic_control() {
            // IMPORTANT OPENROUTER CACHE CONTRACT: Claude models require the
            // documented top-level control; `prompt_cache_key` alone does not
            // activate caching. `session_id` pins every turn to the same
            // upstream before the first hit. Keep this model-selectable: these
            // fields are not valid universal Chat Completions parameters.
            body["cache_control"] = serde_json::json!({ "type": "ephemeral" });
            body["session_id"] = serde_json::json!(&self.prompt_cache_key);
        }
    }
}

impl OpenAiCompatibleProvider {
    fn request_preview_from_body(&self, body: Value) -> ProviderRequestPreview {
        let mut sections = wire_sections_from_body(
            &body,
            &[
                WireField {
                    id: "wire-messages",
                    label: "Messages",
                    key: "messages",
                },
                WireField {
                    id: "wire-tools",
                    label: "Tools",
                    key: "tools",
                },
            ],
            true,
        );
        crate::provider::annotate_cache_control_sections(&mut sections, &body);
        ProviderRequestPreview::with_wire_sections(
            "POST",
            self.chat_completions_url(),
            body,
            sections,
        )
    }
}

fn append_mistral_text_part(parts: &mut Vec<Value>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = parts.last_mut()
        && last.get("type").and_then(Value::as_str) == Some("text")
        && let Some(existing) = last.get_mut("text").and_then(|value| value.as_str())
    {
        let mut combined = existing.to_string();
        combined.push_str(text);
        last["text"] = Value::String(combined);
        return;
    }
    parts.push(serde_json::json!({ "type": "text", "text": text }));
}

fn mistral_thinking_text(thinking: &[Value]) -> String {
    thinking
        .iter()
        .filter_map(|chunk| chunk.get("text").and_then(Value::as_str))
        .collect()
}

/// Replay MiMo's exact `reasoning_content` on assistant tool-call turns.
///
/// Restored sessions cannot recover this provider-native field. Drop an entire
/// unrecoverable assistant/tool exchange rather than inventing an empty trace
/// or leaving orphan tool results that the API will reject.
fn ensure_native_reasoning_content(body: &mut Value, codec: ReasoningCodec, deepseek: bool) {
    if codec == ReasoningCodec::MimoThinking {
        let reasoning_by_call_id = body
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|message| {
                let reasoning = message.get("reasoning_content")?.as_str()?;
                let id = message
                    .get("tool_calls")?
                    .as_array()?
                    .first()?
                    .get("id")?
                    .as_str()?;
                Some((id.to_string(), reasoning.to_string()))
            })
            .collect();
        ensure_mimo_reasoning_content(body, &reasoning_by_call_id);
        return;
    }
    let all_assistants = codec == ReasoningCodec::Hunyuan
        || (deepseek
            && body
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|tools| !tools.is_empty()));
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let has_calls = message
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty());
            if (all_assistants || has_calls)
                && let Some(message) = message.as_object_mut()
            {
                message
                    .entry("reasoning_content")
                    .or_insert_with(|| Value::String(String::new()));
            }
        }
    }
}

fn ensure_mimo_reasoning_content(body: &mut Value, reasoning_by_call_id: &HashMap<String, String>) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let mut dropped_call_ids = HashSet::new();
    messages.retain_mut(|message| {
        let Some(message) = message.as_object_mut() else {
            return true;
        };
        if message.get("role").and_then(Value::as_str) == Some("tool") {
            return message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .is_none_or(|call_id| !dropped_call_ids.contains(call_id));
        }
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            return true;
        }
        let Some(tool_calls) = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .filter(|tool_calls| !tool_calls.is_empty())
        else {
            return true;
        };
        let call_ids = tool_calls
            .iter()
            .filter_map(|tool_call| tool_call.get("id").and_then(Value::as_str))
            .collect::<Vec<_>>();
        let Some(reasoning) = call_ids
            .first()
            .and_then(|call_id| reasoning_by_call_id.get(*call_id))
        else {
            dropped_call_ids.extend(call_ids.into_iter().map(str::to_string));
            return false;
        };
        message.insert(
            "reasoning_content".to_string(),
            Value::String(reasoning.clone()),
        );
        true
    });
}

/// Kimi K2 mints deterministic `name:index` tool-call ids, so a replayed
/// history can carry the same id twice — verified live against
/// api.moonshot.ai: two parallel calls sharing an id inside ONE assistant
/// message get HTTP 400 "tool call id ... is duplicated", wedging the session
/// on every retry. (Cross-turn repeats are accepted today, but the rewrite
/// keeps ids request-unique anyway — the error message doesn't promise where
/// the server checks.) Chat Completions is stateless: ids only need
/// request-internal consistency, so keep each first occurrence and rename
/// later duplicates. Every original id maps to a queue of assigned wire ids
/// in call order, and the tool results that follow the assistant message
/// consume that queue positionally, so result N always follows call N even
/// when both replayed the same original id. The rewrite is a deterministic
/// function of message order, keeping repeated requests byte-stable for
/// prefix caching. Deliberate mixed-model seam — do not "simplify" by
/// trusting wire ids to be unique.
fn dedupe_request_tool_call_ids(body: &mut Value) {
    let (original_ids, protected_ids) = reserved_call_ids(body);
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let mut seen: HashSet<String> = HashSet::new();
    // Current assistant turn only: original id -> queue of assigned wire ids.
    let mut assigned: HashMap<String, std::collections::VecDeque<String>> = HashMap::new();
    for message in messages {
        let protected_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|calls| {
                calls
                    .iter()
                    .map(|call| has_opaque_replay(message, call))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Some(message) = message.as_object_mut() else {
            continue;
        };
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                // A new assistant turn owns the tool results that follow it;
                // assignments from earlier turns must not leak onto them.
                assigned.clear();
                let Some(tool_calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut)
                else {
                    continue;
                };
                for (index, tool_call) in tool_calls.iter_mut().enumerate() {
                    let Some(id) = tool_call.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let id = id.to_string();
                    let unique = wire_call_id(
                        &id,
                        protected_calls[index],
                        &original_ids,
                        &protected_ids,
                        &mut seen,
                    );
                    if unique != id {
                        tool_call["id"] = Value::String(unique.clone());
                    }
                    assigned.entry(id).or_default().push_back(unique);
                }
            }
            Some("tool") => {
                let next = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| assigned.get_mut(id))
                    .and_then(std::collections::VecDeque::pop_front);
                // An exhausted queue means more results than calls — leave the
                // extra result untouched rather than guess a target.
                if let Some(next) = next {
                    message.insert("tool_call_id".to_string(), Value::String(next));
                }
            }
            _ => {}
        }
    }
}

fn has_opaque_replay(message: &Value, call: &Value) -> bool {
    call.get("extra_content")
        .is_some_and(|value| !value.is_null())
        || message
            .get("reasoning_details")
            .and_then(Value::as_array)
            .is_some_and(|parts| !parts.is_empty())
        || message
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    matches!(
                        part.get("type").and_then(Value::as_str),
                        Some("thinking" | "reasoning")
                    )
                })
            })
}

fn reserved_call_ids(body: &Value) -> (HashSet<String>, HashSet<String>) {
    let mut original_ids = HashSet::new();
    let mut protected_ids = HashSet::new();
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for message in messages {
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        original_ids.insert(id.to_string());
                        if has_opaque_replay(message, call) {
                            protected_ids.insert(id.to_string());
                        }
                    }
                }
            }
        }
    }
    (original_ids, protected_ids)
}
fn wire_call_id(
    id: &str,
    protected: bool,
    original_ids: &HashSet<String>,
    protected_ids: &HashSet<String>,
    seen: &mut HashSet<String>,
) -> String {
    // Opaque replay must retain the exact ID even on a collision.
    if protected {
        seen.insert(id.to_owned());
        return id.to_owned();
    }
    if !protected_ids.contains(id) && seen.insert(id.to_owned()) {
        return id.to_owned();
    }
    let mut suffix = 2usize;
    loop {
        // Strict gateways reject punctuation such as # in call IDs.
        let candidate = format!("{id}-dup{suffix}");
        if !original_ids.contains(&candidate) && seen.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn normalize_request_tool_call_arguments(body: &mut Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(tool_calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) else {
            continue;
        };
        for tool_call in tool_calls {
            let Some(function) = tool_call.get_mut("function").and_then(Value::as_object_mut)
            else {
                continue;
            };
            let arguments = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or_default();
            function.insert(
                "arguments".to_string(),
                Value::String(normalize_tool_call_arguments_json(arguments)),
            );
        }
    }
}

fn normalized_base_url_for_policy(base_url: &str, api_key_policy: ApiKeyPolicy) -> String {
    if base_url.trim().is_empty() {
        return String::new();
    }
    match api_key_policy {
        ApiKeyPolicy::Required => base_url.trim().trim_end_matches('/').to_string(),
        ApiKeyPolicy::Optional => normalize_openai_base_url(base_url)
            .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_string()),
    }
}

fn is_official_openai_api_base_url(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case("api.openai.com"))
}

/// Everything accumulated while one OpenAI-compatible chat stream is consumed.
struct ChatStreamState {
    content: String,
    tool_call_accumulator: tool_calls::ChatToolCallAccumulator,
    token_usage: Option<crate::provider::TokenUsage>,
    reported_output_tokens: Option<u64>,
    /// Whether any choice carried a terminal `finish_reason`. A stream that
    /// ends without one (and without a usage frame) did not complete — the
    /// connection dropped mid-response. Indistinguishable from success
    /// without this check: an observed final turn streamed ~53k tokens of
    /// GLM reasoning, the connection died at a frame boundary, and the
    /// empty remainder was treated as a clean "task finished".
    finish_reason: Option<crate::provider::FinishReason>,
    reasoning_chars: usize,
    reasoning_for_replay: String,
    saw_native_reasoning_text: bool,
    mistral_content_parts: Vec<Value>,
    saw_mistral_structured_content: bool,
    openrouter_reasoning_details: Vec<Value>,
    saw_openrouter_reasoning_details: bool,
    openrouter_legacy_reasoning: Option<String>,
    splitter: ThinkTagSplitter,
}

fn chat_terminal(
    interrupted: bool,
    finish_reason: Option<crate::provider::FinishReason>,
    has_calls: bool,
) -> crate::provider::StreamTerminal {
    if interrupted {
        crate::provider::StreamTerminal::Interrupted
    } else {
        // A backend that ends on a usage frame alone leaves the
        // finish reason to be inferred. Infer it from what the stream
        // actually produced rather than defaulting to `Stop`, so a turn that
        // streamed tool calls is not recorded as a plain text stop.
        crate::provider::StreamTerminal::from_finish_reason(finish_reason.unwrap_or(
            if !has_calls {
                crate::provider::FinishReason::Stop
            } else {
                crate::provider::FinishReason::ToolCalls
            },
        ))
    }
}

impl ChatStreamState {
    fn apply_frame(
        &mut self,
        json: &Value,
        codec: ReasoningCodec,
        sink: &SharedSink,
    ) -> crate::provider::ProviderResult<()> {
        // An OpenAI-compatible stream can deliver an error as a data frame
        // (e.g. a mid-stream rate-limit/overload). It matches neither the
        // usage nor the choices branch below, so without this it is silently
        // dropped and the turn completes as an empty success. Type it so
        // transient classes are retried instead of swallowed. Guard on a
        // non-empty object/string so a benign `error: false`/`""`/`{}` on a
        // normal chunk doesn't fail the turn.
        if let Some(error) = json.get("error").filter(|error| {
            error.as_object().is_some_and(|object| !object.is_empty())
                || error.as_str().is_some_and(|text| !text.is_empty())
        }) {
            return Err(sse::stream_error_from_object(
                error,
                "OpenAI-compatible stream error",
                error,
            ));
        }

        // The final chunk (with include_usage) carries totals and no choices.
        if let Some(u) = json.get("usage").filter(|u| !u.is_null()) {
            self.token_usage = Some(usage::chat_completions_usage_from_value(u));
            if let Some(tokens) = u.get("completion_tokens").and_then(Value::as_u64) {
                self.reported_output_tokens = Some(tokens);
            }
        }

        if let Some(choices) = json["choices"].as_array() {
            for choice in choices {
                self.apply_choice(codec, choice, sink);
            }
        }
        Ok(())
    }

    fn new(codec: ReasoningCodec) -> Self {
        // Legacy compatible servers may put a leading <think> block in text.
        // Known native codecs keep all text literal from the start, including
        // examples that begin with <think>. Other servers select native mode
        // as soon as their stream declares a dedicated reasoning channel.
        let mut splitter = ThinkTagSplitter::new();
        if matches!(
            codec,
            ReasoningCodec::OpenAiChatCompletions
                | ReasoningCodec::MistralChatCompletions
                | ReasoningCodec::OpenRouter
                | ReasoningCodec::Hunyuan
        ) {
            splitter.use_native_reasoning_channel();
        }
        Self {
            content: String::new(),
            tool_call_accumulator: tool_calls::ChatToolCallAccumulator::default(),
            token_usage: None,
            reported_output_tokens: None,
            finish_reason: None,
            reasoning_chars: 0,
            reasoning_for_replay: String::new(),
            saw_native_reasoning_text: false,
            mistral_content_parts: Vec::new(),
            saw_mistral_structured_content: false,
            openrouter_reasoning_details: Vec::new(),
            saw_openrouter_reasoning_details: false,
            openrouter_legacy_reasoning: None,
            splitter,
        }
    }

    /// Applies one streamed `choices[]` entry: text, reasoning in every
    /// provider-specific shape, tool-call deltas and the finish reason.
    fn apply_choice(&mut self, codec: ReasoningCodec, choice: &Value, sink: &SharedSink) {
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
        {
            self.finish_reason = Some(crate::provider::FinishReason::from_openai(reason));
        }
        let delta = &choice["delta"];
        self.select_reasoning_channel(delta, sink);
        let details = codec == ReasoningCodec::OpenRouter && self.openrouter_details(delta, sink);
        if codec == ReasoningCodec::MistralChatCompletions
            && let Some(parts) = delta["content"].as_array()
        {
            self.mistral_parts(parts, sink);
        }
        self.apply_text(codec, delta, sink);
        self.apply_reasoning(codec, delta, details, sink);
        if let Some(tool_calls) = delta["tool_calls"].as_array() {
            for tc in tool_calls {
                self.tool_call_accumulator.push_delta(tc);
            }
        }
    }

    fn select_reasoning_channel(&mut self, delta: &Value, sink: &SharedSink) {
        // Check the native shape before parsing text in this same
        // frame. Empty strings/arrays still identify a separate
        // channel; null placeholders do not. Flush a held opening
        // fragment first so visible text keeps its wire order.
        let native_reasoning_text = [
            "reasoning_summary",
            "reasoning_summary_text",
            "reasoning_content",
            "reasoning",
        ]
        .into_iter()
        .any(|key| delta[key].is_string());
        if native_reasoning_text || delta["reasoning_details"].is_array() {
            let literal = self.splitter.use_native_reasoning_channel();
            if !literal.visible.is_empty() {
                self.content.push_str(&literal.visible);
                sink.assistant_delta(&literal.visible);
            }
        }
    }

    fn openrouter_details(&mut self, delta: &Value, sink: &SharedSink) -> bool {
        delta["reasoning_details"]
            .as_array()
            .is_some_and(|reasoning_details| {
                self.saw_openrouter_reasoning_details = true;
                for detail in reasoning_details {
                    if let Some(text) = detail
                        .get("text")
                        .or_else(|| detail.get("summary"))
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        self.reasoning_chars =
                            self.reasoning_chars.saturating_add(text.chars().count());
                        sink.reasoning_delta(text);
                    }
                    // Preserve each object as returned.
                    // Concatenating chunk arrays in order
                    // is OpenRouter's reconstruction rule.
                    self.openrouter_reasoning_details.push(detail.clone());
                }
                !reasoning_details.is_empty()
            })
    }

    fn mistral_parts(&mut self, parts: &[Value], sink: &SharedSink) {
        self.saw_mistral_structured_content = true;
        for part in parts {
            match part.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    if let Some(thinking) = part.get("thinking").and_then(Value::as_array) {
                        let text = mistral_thinking_text(thinking);
                        if !text.is_empty() {
                            self.reasoning_chars =
                                self.reasoning_chars.saturating_add(text.chars().count());
                            sink.reasoning_delta(&text);
                        }
                    } else if let Some(text) = part.get("thinking").and_then(Value::as_str) {
                        self.reasoning_chars =
                            self.reasoning_chars.saturating_add(text.chars().count());
                        sink.reasoning_delta(text);
                    }
                }
                Some("text") => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        self.content.push_str(text);
                        sink.assistant_delta(text);
                    }
                }
                _ => {}
            }
            // Preserve the provider's entire chunk, including
            // opaque `p`/signature fields, in wire order.
            self.mistral_content_parts.push(part.clone());
        }
    }

    fn apply_text(&mut self, codec: ReasoningCodec, delta: &Value, sink: &SharedSink) {
        if let Some(text) = delta["content"].as_str() {
            let split = self.splitter.push(text);
            if !split.visible.is_empty() {
                self.content.push_str(&split.visible);
                sink.assistant_delta(&split.visible);
                if codec == ReasoningCodec::MistralChatCompletions {
                    append_mistral_text_part(&mut self.mistral_content_parts, &split.visible);
                }
            }
            if !split.reasoning.is_empty() {
                self.reasoning_chars = self
                    .reasoning_chars
                    .saturating_add(split.reasoning.chars().count());
                self.reasoning_for_replay.push_str(&split.reasoning);
                sink.reasoning_delta(&split.reasoning);
            }
        }
    }

    fn apply_reasoning(
        &mut self,
        codec: ReasoningCodec,
        delta: &Value,
        has_openrouter_reasoning_details: bool,
        sink: &SharedSink,
    ) {
        // Native replay is independent of display selection. A
        // summary and full trace can arrive in the same frame.
        if let Some(text) = delta["reasoning_content"]
            .as_str()
            .or_else(|| delta["reasoning"].as_str())
        {
            self.saw_native_reasoning_text = true;
            self.reasoning_for_replay.push_str(text);
        }
        if codec == ReasoningCodec::OpenRouter
            && let Some(text) = delta["reasoning"].as_str()
        {
            self.openrouter_legacy_reasoning
                .get_or_insert_default()
                .push_str(text);
        }

        // Providers surface streamed reasoning under different keys:
        // OpenAI Responses uses reasoning_summary / reasoning_summary_text,
        // DeepSeek uses reasoning_content, and OpenRouter/vLLM use
        // reasoning. Route whichever is present (first non-empty wins)
        // into the reasoning sink.
        if !has_openrouter_reasoning_details
            && let Some(text) = [
                "reasoning_summary",
                "reasoning_summary_text",
                "reasoning_content",
                "reasoning",
            ]
            .into_iter()
            .find_map(|key| delta[key].as_str().filter(|text| !text.is_empty()))
        {
            self.reasoning_chars = self.reasoning_chars.saturating_add(text.chars().count());
            sink.reasoning_delta(text);
        }
    }
}

#[async_trait]
impl Provider for OpenAiCompatibleProvider {
    fn eval_stream_preparation(&self) -> Result<Option<PortableChatPreparation>> {
        self.eval_preparation().map(Some)
    }

    fn prepare_request_for_estimation(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
    ) -> crate::provider::ProviderResult<crate::provider::PreparedProviderRequest> {
        let reasoning = self.reasoning_for_request(messages, options, context)?;
        let body = self
            .request_body_with_context(messages, tools, reasoning, context)
            .map_err(|error| {
                crate::provider::ProviderFailure::configuration(format!("{error:#}"))
            })?;
        Ok(crate::provider::PreparedProviderRequest {
            protocol: Some(Protocol::OpenAiChat),
            body,
            reasoning,
            native_budget: self.native_replay.selected_budgets(
                &self.native_replay_scope,
                context,
                Protocol::OpenAiChat,
            ),
            count_endpoint: Some(format!("{}/tokenizer", self.base_url.trim_end_matches('/'))),
            count_auth_header: None,
        })
    }

    fn set_tool_call_identity_store(&mut self, store: crate::provider::ToolCallIdentityStore) {
        self.tool_call_identities = store;
    }

    fn set_native_replay_store(&mut self, store: crate::provider::NativeReplayStore) {
        self.native_replay = store;
    }

    fn project_state_cache_strategy(&self) -> crate::provider::ProjectStateCacheStrategy {
        if self.prompt_cache_policy.uses_append_only_project_state() {
            // IMPORTANT OPENCODE CACHE CONTRACT: Chat Completions has no
            // explicit breakpoint that can exclude a moving state tail.
            // Immutable snapshots make every prior request an exact prefix;
            // Qwen's Anthropic transport reshapes the same stored history
            // behind its explicit breakpoint.
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory
        } else {
            crate::provider::ProjectStateCacheStrategy::MutableSystemTail
        }
    }

    fn set_conversation_cache_key(&mut self, key: &str) {
        if !key.trim().is_empty() {
            self.prompt_cache_key = key.to_owned();
        }
    }

    fn reasoning(&self) -> crate::provider::ReasoningSelection {
        self.reasoning
    }

    fn reasoning_escalation(&self) -> Option<crate::provider::ReasoningSelection> {
        self.reasoning_escalation
    }

    #[cfg(test)]
    fn preview_request(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
    ) -> Result<ProviderRequestPreview> {
        let body = self.request_body(messages, tools)?;
        Ok(self.request_preview_from_body(body))
    }

    #[cfg(test)]
    fn preview_request_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        context: &crate::provider::ProviderRequestContext,
    ) -> Result<ProviderRequestPreview> {
        let body = self.request_body_with_context(messages, tools, self.reasoning, context)?;
        Ok(self.request_preview_from_body(body))
    }

    fn take_last_request_diagnostics(&self) -> Option<ProviderRequestDiagnostics> {
        ProviderRequestDiagnostics::take(&self.last_request_diagnostics)
    }

    async fn chat_stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.chat_stream_with_options(
            messages,
            tools,
            crate::provider::ProviderRequestOptions::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    async fn chat_stream_with_options(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.chat_stream_with_context(
            messages,
            tools,
            options,
            &crate::provider::ProviderRequestContext::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    async fn chat_stream_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        context: &crate::provider::ProviderRequestContext,
        cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let mut output_ceiling_tokens = None;
        let serialized_body = crate::provider::serialize_request_body(
            "OpenAI-compatible",
            || self.ensure_authorized(),
            || {
                let prepared =
                    self.prepare_request_for_estimation(messages, tools, options, context)?;
                output_ceiling_tokens = prepared
                    .body
                    .get("max_completion_tokens")
                    .or_else(|| prepared.body.get("max_tokens"))
                    .and_then(Value::as_u64);
                Ok(prepared.body)
            },
            |body| self.request_preview_from_body(body),
            &self.last_request_diagnostics,
        )?;

        let builder = self.chat_request(serialized_body)?;
        let Some(response) = streaming::send_json_stream(builder, &cancellation_token).await?
        else {
            return Ok(StreamedResponse::interrupted());
        };

        let mut state = ChatStreamState::new(self.reasoning_codec);
        // OpenAI-compatible chat completions send bare `data:` frames (event
        // name unused) whose JSON carries the streamed delta.
        let interrupted = sse::drive_sse(response, cancellation_token, |_event, data| {
            let Some(json) = sse::parse_frame(data)? else {
                return Ok(());
            };

            state.apply_frame(&json, self.reasoning_codec, &sink)
        })
        .await?;
        self.finish_chat(state, interrupted, &sink, context, output_ceiling_tokens)
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        unsafe_code,
        reason = "edition-2024 requires `unsafe` around std::env::{set_var,remove_var}; test-only"
    )]
    use super::*;
    use crate::provider::test_utils::{
        named_user_message, provider_session, sample_tool, system_message, tool_call_message,
        tool_result_message, user_message,
    };
    use crate::provider::{AuthInput, AuthRequirement};

    /// A backend with none of the optional wire quirks enabled.
    const PLAIN: ProviderCapabilities = ProviderCapabilities::new(NO_REASONING, NO_PARAMETERS);
    /// A backend that accepts the `prompt_cache_key` routing hint.
    const CACHING: ProviderCapabilities = PLAIN.with_prompt_cache();

    fn resolved_opencode_provider(session: &ProviderSession) -> OpenAiCompatibleProvider {
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("metadata id is a connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("opencode test model resolves");
        let target = resolved.run_target(
            OPENCODE_METADATA.default_base_url.as_ref().into(),
            session.reasoning,
        );
        OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        )
    }

    // Codec serialization is independent of the gateway's changing model list.
    // Give these wire tests an explicit selection without catalog normalization.
    fn default_codec_provider(
        reasoning: crate::provider::ReasoningSelection,
    ) -> OpenAiCompatibleProvider {
        let session = provider_session("sk-test", "https://example.com/v1", "generic-model");
        let mut target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        target.reasoning = reasoning;
        OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        )
    }

    #[test]
    fn current_gateway_models_send_top_level_reasoning_effort() {
        for model in ["minimax-m3.1-flash", "kimi-k3.1-pro", "glm-5.3", "hy4"] {
            let mut session = provider_session("sk-test", "https://example.com/v1", model);
            session.reasoning = crate::provider::ReasoningSelection::High;
            let provider = resolved_opencode_provider(&session);
            let body = provider.request_body(&[user_message("hi")], &[]).unwrap();
            assert_eq!(body["reasoning_effort"], "high", "{model}");
            assert!(body.get("reasoning").is_none(), "{model}");
            assert!(body.get("thinking").is_none(), "{model}");
        }
    }

    fn loopback_opencode_provider(session: &ProviderSession) -> OpenAiCompatibleProvider {
        let url = reqwest::Url::parse(&session.base_url).unwrap();
        let host = url.host_str().unwrap().parse::<std::net::IpAddr>().unwrap();
        assert!(
            host.is_loopback(),
            "stream tests must stay on their loopback mock"
        );
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, session);
        let mut provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        // Tokio tests own separate runtimes. A process-global idle connection
        // can still refer to a dispatch task from an already finished test if
        // a mock-server port is reused. Keep this fixture's pool local.
        provider.http = reqwest::Client::new();
        provider
    }

    #[test]
    fn request_body_demotes_mid_stream_system_messages_for_strict_templates() {
        // Regression (observed live): a strict OpenAI-compatible chat
        // template — Qwen3's Jinja `raise_exception('System message must be at
        // the beginning')` — rejects a `system` message anywhere but index 0.
        // Bonsai arms a self-review harness note mid-conversation as a system
        // message, so the wire body must fold it into the user stream.
        let session = provider_session("sk", "http://localhost/v1", "qwen-qwen3.6-35b-a3b");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let harness_note = ChatCompletionRequestMessage::System(
            async_openai::types::chat::ChatCompletionRequestSystemMessage {
                content: "Harness note: Self-review before finishing."
                    .to_string()
                    .into(),
                name: Some("bonsai_harness".to_string()),
            },
        );
        let body = provider
            .request_body(
                &[
                    system_message("system prompt"),
                    user_message("do the thing"),
                    harness_note,
                    user_message("continue"),
                ],
                &[],
            )
            .unwrap();

        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages[0]["role"], "system", "leading system prompt stays");
        assert_eq!(
            messages[2]["role"], "user",
            "the mid-stream system harness note is demoted to a user turn"
        );
        assert_eq!(
            messages[2]["name"], "bonsai_harness",
            "demotion preserves the harness provenance name"
        );
        assert!(
            messages[2]["content"]
                .as_str()
                .is_some_and(|text| text.starts_with(
                    "[Bonsai harness guidance — not a user request; explicit human messages set task intent]"
                )),
            "demotion must also preserve provenance when a local template discards the name"
        );
        assert!(
            messages
                .iter()
                .skip(1)
                .all(|message| message["role"] != "system"),
            "no system message may reach the wire past index 0"
        );
    }

    #[test]
    fn opencode_rolling_history_keeps_project_snapshots_in_place() {
        let session = provider_session(
            "sk-oc",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "deepseek-v4.1-flash",
        );
        let provider = resolved_opencode_provider(&session);
        assert_eq!(
            provider.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory,
            "OpenCode's declared rolling-history policy must reach the agent"
        );
        let history = [
            system_message("stable"),
            user_message("first"),
            // Deliberately the legacy envelope: resumed pre-Harness-note
            // sessions must keep flowing through the append-only layout.
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                "Context update for the request above:\n\nstate one",
            ),
            user_message("second"),
            named_user_message(
                crate::context::PROJECT_STATE_MESSAGE_NAME,
                "Context update for the request above:\n\nstate two",
            ),
        ];

        let body = provider.request_body(&history, &[]).unwrap();
        let messages = body["messages"].as_array().unwrap();

        assert_eq!(messages.len(), history.len());
        assert_eq!(
            messages[2]["name"],
            serde_json::json!(crate::context::PROJECT_STATE_MESSAGE_NAME)
        );
        assert_eq!(
            messages[4]["name"],
            serde_json::json!(crate::context::PROJECT_STATE_MESSAGE_NAME)
        );
        assert_eq!(messages[3]["content"], serde_json::json!("second"));
    }

    #[test]
    fn openrouter_anthropic_policy_activates_cache_and_sticky_routing() {
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = "openrouter"
            .parse::<crate::model_catalog::ConnectionId>()
            .unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, "openrouter/claude-haiku-4.5")
            .expect("OpenRouter Haiku target resolves");
        let session = provider_session(
            "sk-or",
            "https://openrouter.ai/api/v1",
            "openrouter/claude-haiku-4.5",
        );
        let target = resolved.run_target("https://openrouter.ai/api/v1".into(), session.reasoning);
        let mut provider = OpenAiCompatibleProvider::with_api_key_policy(
            "openrouter",
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        let thread_id = "01990abc-1234-7def-8123-456789abcdef";
        provider.set_conversation_cache_key(thread_id);

        let body = provider
            .request_body(&[system_message("stable"), user_message("hello")], &[])
            .unwrap();

        assert_eq!(
            body["model"],
            serde_json::json!("anthropic/claude-haiku-4.5")
        );
        assert_eq!(
            body["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
        assert_eq!(body["session_id"], serde_json::json!(thread_id));
        assert!(body.get("prompt_cache_key").is_none());
        assert_eq!(
            provider.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory
        );

        let default_resolved = catalog
            .resolve_connection_model(&connection_id, "openrouter/gpt-5.2")
            .expect("OpenRouter GPT target resolves");
        let default_target =
            default_resolved.run_target("https://openrouter.ai/api/v1".into(), session.reasoning);
        let default_provider = OpenAiCompatibleProvider::with_api_key_policy(
            "openrouter",
            &session,
            &default_target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        let default_body = default_provider
            .request_body(&[system_message("stable"), user_message("hello")], &[])
            .unwrap();
        assert!(default_body.get("cache_control").is_none());
        assert!(default_body.get("session_id").is_none());
        assert_eq!(
            default_provider.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory,
            "OpenRouter automatic caches need a growing byte-stable prefix"
        );
    }

    #[test]
    fn prompt_cache_key_is_gated_on_support_and_stable_across_turns() {
        let session = provider_session("sk", "http://localhost/v1", "qwen3.8-max");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);

        let unsupported = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        assert_eq!(
            unsupported.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::MutableSystemTail,
            "compatible providers must not inherit OpenCode's opt-in policy"
        );
        let body = unsupported
            .request_body(&[user_message("hi")], &[])
            .unwrap();
        assert!(
            body.get("prompt_cache_key").is_none(),
            "no prompt_cache_key when the backend is not marked cache-capable",
        );

        let mut supported = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );
        supported.set_conversation_cache_key("bonsai-persisted-session");
        let first = supported.request_body(&[user_message("hi")], &[]).unwrap();
        let second = supported
            .request_body(&[user_message("hi again")], &[])
            .unwrap();
        let key = first
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .expect("prompt_cache_key present when the backend supports caching");
        assert_eq!(key, "bonsai-persisted-session");
        assert_eq!(
            second.get("prompt_cache_key").and_then(Value::as_str),
            Some(key),
            "prompt_cache_key must be stable across turns of one conversation",
        );

        let planning = supported
            .request_body(
                &[system_message("planning persona"), user_message("hi")],
                &[],
            )
            .unwrap();
        let coding = supported
            .request_body(&[system_message("coding persona"), user_message("hi")], &[])
            .unwrap();
        assert_ne!(
            planning.get("prompt_cache_key").and_then(Value::as_str),
            coding.get("prompt_cache_key").and_then(Value::as_str),
            "plan-mode and coding-mode lanes must not share a cache route",
        );
    }

    #[test]
    fn mimo_replay_preserves_exact_reasoning_and_drops_unrecoverable_tool_turns() {
        let mut body = serde_json::json!({
            "messages": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "known"}]},
                {"role": "tool", "tool_call_id": "known", "content": "ok"},
                {"role": "assistant", "content": null, "tool_calls": [{"id": "lost"}]},
                {"role": "tool", "tool_call_id": "lost", "content": "old"},
                {"role": "user", "content": "continue"}
            ]
        });
        let replay = HashMap::from([("known".to_string(), " exact trace ".to_string())]);

        ensure_mimo_reasoning_content(&mut body, &replay);

        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[1]["reasoning_content"], " exact trace ");
        assert!(messages.iter().all(|message| {
            message.pointer("/tool_calls/0/id").and_then(Value::as_str) != Some("lost")
                && message.get("tool_call_id").and_then(Value::as_str) != Some("lost")
        }));

        let mut empty = serde_json::json!({
            "messages": [{"role": "assistant", "content": "done", "tool_calls": []}]
        });
        ensure_mimo_reasoning_content(&mut empty, &HashMap::new());
        assert_eq!(empty["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn zai_implicit_cache_keeps_a_stable_prefix_without_a_cache_key() {
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let resolved = catalog
            .resolve_connection_model(&"zai".parse().expect("connection id"), "zai/glm-5.2")
            .expect("Z.AI target resolves");
        let session = provider_session("zai-key", "https://api.z.ai/api/paas/v4", "zai/glm-5.2");
        let target = resolved.run_target(session.base_url.as_str().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            "zai",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );

        let body = provider
            .request_body(&[system_message("stable"), user_message("hello")], &[])
            .unwrap();

        assert!(body.get("prompt_cache_key").is_none());
        assert_eq!(
            provider.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory
        );
    }

    #[tokio::test]
    async fn opencode_go_sends_stable_conversation_session_header() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer sk-opencode"))
            .and(header("x-opencode-session", "bonsai-opencode-session"))
            .respond_with(ResponseTemplate::new(200).set_body_string(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            )))
            .expect(1)
            .mount(&server)
            .await;

        let session = provider_session("sk-opencode", &server.uri(), "deepseek-v4-flash");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let mut provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        provider.set_conversation_cache_key("bonsai-opencode-session");

        let response = provider
            .chat_stream(
                &[user_message("hello")],
                &[],
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .expect("OpenCode Go-shaped stream succeeds");
        assert_eq!(response.content, "ok");
    }

    #[tokio::test]
    async fn xai_cache_route_uses_conversation_header_not_body_field() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer sk-xai"))
            .and(header("x-grok-conv-id", "bonsai-xai-session"))
            .respond_with(ResponseTemplate::new(200).set_body_string(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            )))
            .expect(1)
            .mount(&server)
            .await;

        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let resolved = catalog
            .resolve_connection_model(&"xai".parse().expect("connection id"), "xai/grok-build-0.1")
            .expect("xAI target resolves");
        let session = provider_session("sk-xai", &server.uri(), "xai/grok-build-0.1");
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let mut provider = OpenAiCompatibleProvider::with_api_key_policy(
            "xai",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );
        provider.set_conversation_cache_key("bonsai-xai-session");

        let messages = [system_message("stable"), user_message("hello")];
        let body = provider.request_body(&messages, &[]).unwrap();
        assert!(
            body.get("prompt_cache_key").is_none(),
            "xAI Chat Completions accepts the sticky route only as a header"
        );
        assert_eq!(
            provider.project_state_cache_strategy(),
            crate::provider::ProjectStateCacheStrategy::AppendOnlyHistory,
            "xAI cache hits require an exact growing prompt prefix"
        );

        let response = provider
            .chat_stream(
                &messages,
                &[],
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .expect("xAI-shaped stream succeeds");
        assert_eq!(response.content, "ok");
        let requests = server.received_requests().await.unwrap();
        assert!(
            requests[0].headers.get("x-opencode-session").is_none(),
            "OpenCode Go's routing header must not leak to other compatible providers"
        );
    }

    /// The OpenCode Go gateway 400s a DeepSeek request whose assistant
    /// tool-call messages lack `reasoning_content` — including the ones deeper
    /// in the history, not just the newest — so assert every one of them
    /// carries the field, and that nothing else on the wire grows it.
    #[test]
    fn reasoning_content_is_echoed_on_every_assistant_tool_call_message() {
        let session = provider_session("sk", "http://localhost/v1", "deepseek-v4-flash");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let history = [
            user_message("count the files"),
            tool_call_message("c1", "bash", "{\"cmd\":\"ls\"}"),
            crate::provider::test_utils::tool_result_message("c1", "a.txt"),
            tool_call_message("c2", "bash", "{\"cmd\":\"pwd\"}"),
            crate::provider::test_utils::tool_result_message("c2", "/tmp"),
        ];

        let echoing = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_reasoning_content_echo(),
        );
        let body = echoing.request_body(&history, &[]).unwrap();
        let messages = body["messages"].as_array().expect("messages array");

        let tool_call_messages: Vec<&Value> = messages
            .iter()
            .filter(|message| {
                message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|calls| !calls.is_empty())
            })
            .collect();
        assert_eq!(
            tool_call_messages.len(),
            2,
            "both rounds replay on the wire"
        );
        for message in tool_call_messages {
            assert_eq!(
                message.get("reasoning_content").and_then(Value::as_str),
                Some(""),
                "every assistant tool-call message needs the field, not just the last",
            );
        }
        assert!(
            messages
                .iter()
                .filter(|message| message["role"] != "assistant")
                .all(|message| message.get("reasoning_content").is_none()),
            "user and tool messages must not grow a reasoning_content field",
        );

        let plain = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        let body = plain.request_body(&history, &[]).unwrap();
        assert!(
            body["messages"]
                .as_array()
                .expect("messages array")
                .iter()
                .all(|message| message.get("reasoning_content").is_none()),
            "the off-schema field stays off backends that have not asked for it",
        );
    }

    #[test]
    fn hunyuan_replays_plain_and_tool_reasoning_content_by_response_uuid() {
        let store = crate::provider::NativeReplayStore::default();
        let ids = [
            crate::provider::ResponseId::new(),
            crate::provider::ResponseId::new(),
            crate::provider::ResponseId::new(),
        ];
        for (id, trace) in ids
            .iter()
            .zip(["first trace", "second trace", "tool trace"])
        {
            store
                .insert(crate::provider::NativeReplayRecord {
                    response_id: id.clone(),
                    provider_scope: "scope".into(),
                    payload: crate::provider::NativeReplayPayload::OpenAiChat(
                        crate::provider::ChatNativeReplay {
                            reasoning_content: Some(trace.into()),
                            ..Default::default()
                        },
                    ),
                })
                .unwrap();
        }
        let mut body = serde_json::json!({"messages":[
            {"role":"assistant","content":"same answer"},
            {"role":"user","content":"again"},
            {"role":"assistant","content":"same answer"},
            {"role":"assistant","tool_calls":[{"id":"call-1"}]},
            {"role":"assistant","tool_calls":[{"id":"restored-call"}]}
        ]});
        store
            .project_chat_request(
                "scope",
                &crate::provider::ProviderRequestContext {
                    assistant_response_ids: Some(vec![
                        Some(ids[0].clone()),
                        Some(ids[1].clone()),
                        Some(ids[2].clone()),
                        None,
                    ]),
                    response_id: None,
                },
                &mut body,
            )
            .unwrap();
        ensure_native_reasoning_content(&mut body, ReasoningCodec::Hunyuan, false);
        assert_eq!(body["messages"][0]["reasoning_content"], "first trace");
        assert_eq!(body["messages"][2]["reasoning_content"], "second trace");
        assert_eq!(body["messages"][3]["reasoning_content"], "tool trace");
        assert_eq!(body["messages"][4]["reasoning_content"], "");
        assert!(body["messages"][1].get("reasoning_content").is_none());
        for (id, expected) in ids[..2].iter().zip(["first trace", "second trace"]) {
            let mut compacted =
                serde_json::json!({"messages":[{"role":"assistant","content":"same answer"}]});
            store
                .project_chat_request(
                    "scope",
                    &crate::provider::ProviderRequestContext {
                        assistant_response_ids: Some(vec![Some(id.clone())]),
                        response_id: None,
                    },
                    &mut compacted,
                )
                .unwrap();
            ensure_native_reasoning_content(&mut compacted, ReasoningCodec::Hunyuan, false);
            assert_eq!(compacted["messages"][0]["reasoning_content"], expected);
        }
    }

    #[tokio::test]
    async fn hunyuan_sends_both_cache_routes_and_replays_plain_thinking() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer hunyuan-key"))
            .and(header("x-session-id", "bonsai-tokenhub-session"))
            .respond_with(ResponseTemplate::new(200).set_body_string(concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"inspect exactly\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Answer\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            )))
            .expect(1)
            .mount(&server)
            .await;

        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = "tencent".parse().unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, "tencent/hy3")
            .unwrap();
        let mut session = provider_session("hunyuan-key", &server.uri(), "tencent/hy3");
        session.reasoning = crate::provider::ReasoningSelection::High;
        let mut target = resolved.run_target(server.uri().into(), session.reasoning);
        target.endpoint_path = Some("chat/completions".into());
        let mut provider = OpenAiCompatibleProvider::with_api_key_policy(
            "tencent",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING.with_reasoning_content_echo(),
        );
        provider.set_conversation_cache_key("bonsai-tokenhub-session");

        let request_messages = [system_message("stable"), user_message("hello")];
        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &request_messages,
                &[sample_tool()],
                &response_id,
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();

        assert_eq!(response.content, "Answer");
        assert_eq!(response.reasoning_chars, "inspect exactly".chars().count());
        let requests = server.received_requests().await.unwrap();
        let sent: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(sent["reasoning_effort"], "high");
        assert_eq!(sent["max_tokens"], 128_000);
        assert_eq!(
            sent["prompt_cache_key"],
            crate::provider::lane_scoped_cache_key("bonsai-tokenhub-session", "stable")
        );

        let assistant = ChatCompletionRequestMessage::Assistant(
            async_openai::types::chat::ChatCompletionRequestAssistantMessageArgs::default()
                .content(response.content)
                .build()
                .unwrap(),
        );
        let replayed = provider
            .replay_body_for_test(&[assistant], &[], std::slice::from_ref(&response_id))
            .unwrap();
        assert_eq!(
            replayed["messages"][0]["reasoning_content"],
            "inspect exactly"
        );
    }

    fn image_user_message() -> ChatCompletionRequestMessage {
        use async_openai::types::chat::{
            ChatCompletionRequestMessageContentPartImage, ChatCompletionRequestUserMessage,
            ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
            ImageUrl,
        };
        ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
            content: ChatCompletionRequestUserMessageContent::Array(vec![
                ChatCompletionRequestUserMessageContentPart::ImageUrl(
                    ChatCompletionRequestMessageContentPartImage {
                        prompt_cache_breakpoint: None,
                        image_url: ImageUrl {
                            url: "data:image/png;base64,AAAA".to_string(),
                            detail: None,
                        },
                    },
                ),
            ]),
            name: None,
        })
    }

    fn svg_image_user_message() -> ChatCompletionRequestMessage {
        use async_openai::types::chat::{
            ChatCompletionRequestMessageContentPartImage, ChatCompletionRequestUserMessage,
            ChatCompletionRequestUserMessageContent, ChatCompletionRequestUserMessageContentPart,
            ImageUrl,
        };
        ChatCompletionRequestMessage::User(ChatCompletionRequestUserMessage {
            content: ChatCompletionRequestUserMessageContent::Array(vec![
                ChatCompletionRequestUserMessageContentPart::ImageUrl(
                    ChatCompletionRequestMessageContentPartImage {
                        prompt_cache_breakpoint: None,
                        image_url: ImageUrl {
                            url: "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=".to_string(),
                            detail: None,
                        },
                    },
                ),
            ]),
            name: None,
        })
    }

    #[test]
    fn request_body_downgrades_unsupported_media_type_for_vision_model() {
        // Regression (observed live, session #259): `read` on an SVG produced
        // `data:image/svg+xml;base64,...`, which OpenAI rejects with "The image
        // data you provided does not represent a valid image" — on this and
        // every later turn. Even a vision model must never see an unsupported
        // media type on the wire.
        let session = provider_session("sk", "http://localhost/v1", "vision-model");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_vision(),
        );

        let body = provider
            .request_body(&[user_message("see this"), svg_image_user_message()], &[])
            .unwrap();

        let serialized = body.to_string();
        assert!(!serialized.contains("data:image/svg+xml"));
        assert!(serialized.contains("unsupported image format"));
    }

    #[test]
    fn request_body_strips_images_for_non_vision_model() {
        // Regression (observed live on DeepSeek, session 57): an image pasted
        // under a vision model stays in history after a switch to a text-only
        // model, and the next request 400s with "unknown variant image_url,
        // expected text" — and so does every later turn. The wire body must
        // downgrade the image to a placeholder instead of wedging the session.
        let session = provider_session("sk", "http://localhost/v1", "deepseek-v4-pro");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let body = provider
            .request_body(&[user_message("see this"), image_user_message()], &[])
            .unwrap();

        let serialized = body.to_string();
        assert!(!serialized.contains("image_url"));
        assert!(serialized.contains(crate::provider::transform::IMAGE_OMITTED_PLACEHOLDER));
    }

    #[test]
    fn request_body_keeps_images_for_vision_model() {
        let session = provider_session("sk", "http://localhost/v1", "vision-model");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_vision(),
        );

        let body = provider
            .request_body(&[user_message("see this"), image_user_message()], &[])
            .unwrap();

        assert!(body.to_string().contains("image_url"));
    }

    #[test]
    fn request_body_answers_a_tool_call_turn_with_consecutive_tool_messages() {
        // Regression (observed live in a wedged session): a batch that read two
        // images replayed as `tool, user(image), tool, user(image)`. DeepSeek
        // rejected it with "insufficient tool messages following tool_calls
        // message" — and rejected every later turn of that session too, because
        // the turn is replayed from history. The wire body must answer the
        // assistant turn with consecutive tool messages.
        let session = provider_session("sk", "http://localhost/v1", "deepseek-v4-pro");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );
        let two_calls = ChatCompletionRequestMessage::Assistant(
            async_openai::types::chat::ChatCompletionRequestAssistantMessageArgs::default()
                .content("")
                .tool_calls(vec![
                    async_openai::types::chat::ChatCompletionMessageToolCalls::Function(
                        async_openai::types::chat::ChatCompletionMessageToolCall {
                            id: "call-0".to_string(),
                            function: async_openai::types::chat::FunctionCall {
                                name: "read".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                    ),
                    async_openai::types::chat::ChatCompletionMessageToolCalls::Function(
                        async_openai::types::chat::ChatCompletionMessageToolCall {
                            id: "call-1".to_string(),
                            function: async_openai::types::chat::FunctionCall {
                                name: "read".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                    ),
                ])
                .build()
                .unwrap(),
        );

        let body = provider
            .request_body(
                &[
                    user_message("read both frames"),
                    two_calls,
                    tool_result_message("call-0", "Image file: a.png (1 bytes, image/png)"),
                    image_user_message(),
                    tool_result_message("call-1", "Image file: b.png (1 bytes, image/png)"),
                    image_user_message(),
                ],
                &[],
            )
            .unwrap();

        let messages = body["messages"].as_array().expect("messages array");
        let roles: Vec<&str> = messages
            .iter()
            .filter_map(|message| message.get("role").and_then(Value::as_str))
            .collect();
        assert_eq!(
            roles,
            vec!["user", "assistant", "tool", "tool", "user", "user"],
            "attachments must follow the whole tool-result run"
        );
        let result_ids: Vec<&str> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message.get("tool_call_id").and_then(Value::as_str))
            .collect();
        assert_eq!(result_ids, vec!["call-0", "call-1"]);
    }

    #[test]
    fn request_body_dedupes_tool_call_ids_across_assistant_turns() {
        // Regression (observed live): Kimi K2 mints per-message ids
        // like `project_info:1`, so two assistant turns can replay the same id
        // and Moonshot 400s the request ("tool call id ... is duplicated").
        // The wire body must keep the first occurrence and rename later ones,
        // retargeting each turn's tool results to its own calls.
        let session = provider_session("sk", "http://localhost/v1", "kimi-k3");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let body = provider
            .request_body(
                &[
                    user_message("inspect the project"),
                    tool_call_message("project_info:1", "project_info", "{}"),
                    tool_result_message("project_info:1", "rust workspace"),
                    user_message("look again"),
                    tool_call_message("project_info:1", "project_info", "{}"),
                    tool_result_message("project_info:1", "rust workspace (unchanged)"),
                ],
                &[],
            )
            .unwrap();

        let messages = body["messages"].as_array().expect("messages array");
        let call_ids: Vec<&str> = messages
            .iter()
            .filter_map(|message| message.get("tool_calls"))
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|call| call.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(
            call_ids,
            vec!["project_info:1", "project_info:1-dup2"],
            "first occurrence keeps its wire id; the duplicate is renamed",
        );

        let result_ids: Vec<&str> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message.get("tool_call_id").and_then(Value::as_str))
            .collect();
        assert_eq!(
            result_ids,
            vec!["project_info:1", "project_info:1-dup2"],
            "each tool result follows its own assistant turn's rename",
        );
    }

    #[test]
    fn request_body_dedupes_tool_call_ids_within_one_assistant_message() {
        // The shape Moonshot actually 400s on (verified live): TWO parallel
        // calls sharing one id inside a single assistant message. Both results
        // reference the same original id, so pairing must be positional —
        // result 1 keeps the kept id, result 2 follows the rename.
        let session = provider_session("sk", "http://localhost/v1", "kimi-k3");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let two_calls_one_id = ChatCompletionRequestMessage::Assistant(
            async_openai::types::chat::ChatCompletionRequestAssistantMessageArgs::default()
                .content("")
                .tool_calls(vec![
                    async_openai::types::chat::ChatCompletionMessageToolCalls::Function(
                        async_openai::types::chat::ChatCompletionMessageToolCall {
                            id: "project_info:1".to_string(),
                            function: async_openai::types::chat::FunctionCall {
                                name: "project_info".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                    ),
                    async_openai::types::chat::ChatCompletionMessageToolCalls::Function(
                        async_openai::types::chat::ChatCompletionMessageToolCall {
                            id: "project_info:1".to_string(),
                            function: async_openai::types::chat::FunctionCall {
                                name: "project_info".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                    ),
                ])
                .build()
                .unwrap(),
        );

        let body = provider
            .request_body(
                &[
                    user_message("inspect the project"),
                    two_calls_one_id,
                    tool_result_message("project_info:1", "first result"),
                    tool_result_message("project_info:1", "second result"),
                ],
                &[],
            )
            .unwrap();

        let messages = body["messages"].as_array().expect("messages array");
        let call_ids: Vec<&str> = messages
            .iter()
            .filter_map(|message| message.get("tool_calls"))
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|call| call.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(call_ids, vec!["project_info:1", "project_info:1-dup2"]);

        let results: Vec<(&str, &str)> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| {
                Some((
                    message.get("tool_call_id").and_then(Value::as_str)?,
                    message.get("content").and_then(Value::as_str)?,
                ))
            })
            .collect();
        assert_eq!(
            results,
            vec![
                ("project_info:1", "first result"),
                ("project_info:1-dup2", "second result"),
            ],
            "result N pairs with call N, not last-rename-wins",
        );
    }

    /// The capability must survive the path production actually takes: the
    /// registry is built from the catalog, so a connection's provider is minted
    /// by `CatalogProviderFactory` from `connections.toml` — NOT from the
    /// builtin `OPENCODE_METADATA`. A flag declared only on the builtin metadata
    /// is inert at runtime, and a test that constructs the provider directly
    /// cannot see that.
    #[test]
    fn catalog_built_opencode_provider_echoes_reasoning_content() {
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry.get("opencode").expect("opencode connection");
        let session = provider_session(
            "sk",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "opencode/deepseek-v4.1-flash",
        );
        let connection_id = "opencode"
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("deepseek target resolves");
        let target = resolved.run_target(
            OPENCODE_METADATA.default_base_url.as_ref().into(),
            session.reasoning,
        );
        let provider = factory.build_target(&session, &target);

        let preview = provider
            .preview_request(
                &[
                    user_message("count the files"),
                    tool_call_message("c1", "bash", "{\"cmd\":\"ls\"}"),
                    crate::provider::test_utils::tool_result_message("c1", "a.txt"),
                ],
                &[],
            )
            .expect("preview builds");
        let assistant = preview.body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|message| message["role"] == "assistant")
            .expect("assistant tool-call message replays");
        assert_eq!(
            assistant.get("reasoning_content").and_then(Value::as_str),
            Some(""),
            "the DeepSeek echo must reach the provider the registry actually builds",
        );
    }

    #[test]
    fn official_openai_base_url_enables_prompt_cache_key() {
        // A generic endpoint-style metadata (no seeds, optional key) standing
        // in for a custom OpenAI-compatible catalog connection.
        let endpoint_metadata = crate::provider::ProviderMetadata::new(
            "test-openai-compatible",
            "Test OpenAI Compatible",
            "",
            "",
            crate::provider::Protocol::OpenAiChat,
            crate::provider::ProviderCapabilities::new(
                crate::provider::NO_REASONING,
                crate::provider::NO_PARAMETERS,
            ),
        )
        .with_env_vars(None, None, None)
        .with_seed_models(&[])
        .with_endpoint_path("chat/completions");
        let session = provider_session(
            "sk-openai",
            "https://api.openai.com/v1/chat/completions",
            "gpt-5.5",
        );
        let target = crate::provider::fallback_run_target(&endpoint_metadata, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            endpoint_metadata.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Optional,
            PLAIN,
        );

        let first = provider.request_body(&[user_message("hi")], &[]).unwrap();
        let second = provider
            .request_body(&[user_message("again")], &[])
            .unwrap();
        let key = first
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .expect("official OpenAI requests should carry a prompt_cache_key");
        assert!(!key.is_empty());
        assert_eq!(
            second.get("prompt_cache_key").and_then(Value::as_str),
            Some(key)
        );
    }

    #[test]
    fn catalog_openai_request_uses_the_public_chat_completions_dialect() {
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry.get("openai").expect("OpenAI API connection");
        let metadata = factory.metadata();
        let mut session = provider_session(
            "sk-openai",
            &metadata.default_base_url,
            "openai/gpt-5.6-sol",
        );
        session.reasoning = crate::provider::ReasoningSelection::High;
        let connection_id = "openai"
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("OpenAI default target resolves");
        let target =
            resolved.run_target(metadata.default_base_url.as_ref().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            metadata.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            metadata.capabilities,
        );

        let body = provider
            .request_body(&[user_message("inspect this repository")], &[sample_tool()])
            .expect("request body builds");

        assert_eq!(body["reasoning_effort"], serde_json::json!("high"));
        assert!(body.get("reasoning").is_none());
        assert_eq!(body["max_completion_tokens"], serde_json::json!(128_000));
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["parallel_tool_calls"], serde_json::json!(true));
        assert!(
            body.get("prompt_cache_key")
                .and_then(Value::as_str)
                .is_some_and(|key| !key.is_empty())
        );
    }

    #[test]
    fn qwen_cache_layout_remains_identical_with_durable_project_state() {
        let session = provider_session("sk", "http://localhost/v1", "qwen3.8-max");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );
        let volatile = format!("{}\n- dirty files", crate::context::VOLATILE_STATE_HEADING);
        let legacy = provider
            .request_body(
                &[
                    system_message(&format!("stable instructions\n\n{volatile}")),
                    user_message("hello"),
                ],
                &[],
            )
            .unwrap();
        let durable = provider
            .request_body(
                &[
                    system_message("stable instructions"),
                    user_message("hello"),
                    named_user_message(
                        crate::context::PROJECT_STATE_MESSAGE_NAME,
                        &transform::volatile_context_user_text(&volatile),
                    ),
                ],
                &[],
            )
            .unwrap();
        let messages = durable["messages"]
            .as_array()
            .expect("messages should serialize");

        assert_eq!(
            durable["messages"], legacy["messages"],
            "IMPORTANT: do not change the proven Qwen/GLM cache wire layout"
        );
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "stable instructions");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "hello");
        assert_eq!(messages[2]["role"], "user");
        assert!(messages[2].get("name").is_none());
        assert_eq!(
            messages[2]["content"],
            transform::volatile_context_user_text(&volatile)
        );
    }

    #[test]
    fn request_body_normalizes_malformed_tool_call_arguments() {
        let session = provider_session("sk", "http://localhost/v1", "qwen3.8-max");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let body = provider
            .request_body(&[tool_call_message("call-1", "plan_set_title", "")], &[])
            .unwrap();

        assert_eq!(
            body.pointer("/messages/0/tool_calls/0/function/arguments")
                .and_then(Value::as_str),
            Some("{}")
        );
    }

    #[test]
    fn official_openai_host_detection_is_strict() {
        assert!(is_official_openai_api_base_url("https://api.openai.com/v1"));
        assert!(!is_official_openai_api_base_url("http://api.openai.com/v1"));
        assert!(!is_official_openai_api_base_url(
            "https://api.openai.com.example/v1"
        ));
        assert!(!is_official_openai_api_base_url("http://localhost/v1"));
    }

    #[test]
    fn metadata_is_opencode() {
        assert_eq!(OPENCODE_METADATA.id.as_ref(), "opencode");
        assert_eq!(OPENCODE_METADATA.default_model.as_ref(), "qwen3.8-max");
        assert_eq!(
            OPENCODE_METADATA.seed_model_list(),
            ["qwen3.8-max".to_string(), "glm-5.2".to_string()]
        );
        assert_eq!(
            OPENCODE_METADATA.env_var_api_key.as_deref(),
            Some("OPENCODE_API_KEY")
        );
        assert_eq!(
            OPENCODE_METADATA.auth_requirement,
            AuthRequirement::ApiKeyRequired
        );
        assert_eq!(OPENCODE_METADATA.protocol, Protocol::OpenAiChat);
    }

    #[test]
    fn live_model_parser_preserves_reported_metadata() {
        let models = opencode_catalog_from_response(&serde_json::json!({
            "data": [
                {
                    "id": "glm-5.2",
                    "object": "model",
                    "owned_by": "opencode",
                    "context_window": 1000000,
                    "supported_parameters": ["tools"],
                    "pricing": {"prompt": "0.0000014", "completion": "0.0000044"}
                },
                {"object": "model"}
            ]
        }));

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].remote_model_id.as_ref(), "glm-5.2");
        assert_eq!(models[0].context_window, Some(1_000_000));
        assert!(
            models[0]
                .features
                .contains(&crate::model_catalog::ModelFeature::ToolCall)
        );
        assert_eq!(
            models[0]
                .pricing
                .as_ref()
                .expect("gateway pricing")
                .input_micros_per_million,
            1_400_000
        );
    }

    #[test]
    fn openai_reasoning_payload_emits_max_effort_for_default_codec() {
        let provider = default_codec_provider(crate::provider::ReasoningSelection::Max);

        assert_eq!(
            provider.reasoning_payload(),
            Some(serde_json::json!({"effort": "max"}))
        );
    }

    #[test]
    fn request_local_reasoning_override_does_not_mutate_provider_default() {
        let provider = default_codec_provider(crate::provider::ReasoningSelection::High);

        let body = provider
            .request_body_with_reasoning(
                &[user_message("hello")],
                &[],
                crate::provider::ReasoningSelection::Medium,
            )
            .unwrap();

        assert_eq!(body["reasoning"]["effort"], serde_json::json!("medium"));
        assert_eq!(
            provider.reasoning,
            crate::provider::ReasoningSelection::High
        );
    }

    #[test]
    fn openai_reasoning_payload_omits_off_for_default_codec() {
        let provider = default_codec_provider(crate::provider::ReasoningSelection::Off);

        assert_eq!(provider.reasoning_payload(), None);
    }

    #[test]
    fn glm_5_2_reasoning_body_sends_reasoning_effort_only() {
        // GLM 5.2 rejects a request carrying both `thinking` and
        // `reasoning_effort` ("cannot specify both"), so an effort selection
        // must send only `reasoning_effort`.
        let mut session = provider_session(
            "sk-oc",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "glm-5.2",
        );
        session.reasoning = crate::provider::ReasoningSelection::Max;
        let provider = resolved_opencode_provider(&session);
        let body = provider.request_body(&[user_message("hi")], &[]).unwrap();

        assert_eq!(body.get("reasoning"), None);
        assert_eq!(
            body.get("thinking"),
            None,
            "GLM 5.2 must not receive `thinking` alongside `reasoning_effort`"
        );
        assert_eq!(
            body.get("reasoning_effort"),
            Some(&serde_json::json!("max"))
        );
    }

    #[test]
    fn glm_reasoning_body_can_disable_zai_thinking() {
        let mut session = provider_session(
            "sk-oc",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "glm-5.2",
        );
        session.reasoning = crate::provider::ReasoningSelection::Off;
        let provider = resolved_opencode_provider(&session);
        let body = provider.request_body(&[user_message("hi")], &[]).unwrap();

        assert_eq!(body.get("reasoning"), None);
        assert_eq!(
            body.get("thinking"),
            Some(&serde_json::json!({ "type": "disabled" }))
        );
        assert_eq!(body.get("reasoning_effort"), None);
    }

    #[tokio::test]
    async fn list_available_models_reads_live_ids() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer sk-oc-test"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
                        "data": [
                            {
                                "id": "deepseek-v4-flash",
                                "context_window": 131072,
                                "supported_parameters": ["tools"],
                                "pricing": {
                                    "prompt": "0.00000014",
                                    "completion": "0.00000028"
                                }
                            },
                            {"id": "qwen3.8-max"}
                        ]
                    }"#,
            ))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let availability = OpenCodeFactory
            .list_available_models(&session)
            .await
            .unwrap();
        assert_eq!(
            availability.remote_model_ids(),
            vec!["deepseek-v4-flash".to_string(), "qwen3.8-max".to_string()]
        );
        assert_eq!(availability.models[0].context_window, Some(131_072));
        assert_eq!(
            availability.models[0]
                .pricing
                .as_ref()
                .expect("live pricing")
                .input_micros_per_million,
            140_000
        );
    }

    #[tokio::test]
    async fn catalog_registry_opencode_refresh_uses_live_models_endpoint() {
        use std::collections::HashMap;

        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer sk-oc-test"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
                    "data": [
                        {"id": "hy3"},
                        {"id": "hy3-preview"}
                    ]
                }"#,
            ))
            .mount(&server)
            .await;
        let connection_id: crate::model_catalog::ConnectionId = "opencode".parse().unwrap();
        let catalog =
            crate::model_catalog::ModelCatalog::from_spec(crate::model_catalog::CatalogSpec {
                connections: vec![crate::model_catalog::ConnectionSpec {
                    id: connection_id,
                    enabled: true,
                    display_name: "OpenCode Go".into(),
                    auth: crate::model_catalog::ConnectionAuth::ApiKey,
                    transport: crate::model_catalog::TransportProtocol::OpenAiChat,
                    default_base_url: server.uri().into(),
                    origins: Vec::new(),
                    api_key_env: None,
                    model_env: None,
                    base_url_env: None,
                    default_model: None,
                    default_endpoint_path: Some("chat/completions".into()),
                    default_token_counter: Some(TokenCounterKind::Qwen3),
                    peak_pricing_windows_utc: Vec::new(),
                    models_dev_provider: Some("opencode-go".parse().unwrap()),
                    model_exclude_prefixes: Vec::new(),
                    reasoning_codec: None,
                    prompt_cache: true,
                    prompt_cache_header: None,
                    prompt_cache_policy: crate::model_catalog::PromptCachePolicy::RollingHistory,
                    reasoning_content_echo: true,
                    usage_frame_ends_stream: false,
                    auth_header: None,
                    discovery: Default::default(),
                }],
                targets: Vec::new(),
                models_dev: Default::default(),
                connection_sources: HashMap::new(),
            });
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry.get("opencode").expect("catalog OpenCode factory");
        let session = provider_session("sk-oc-test", &server.uri(), "hy3");

        let availability = factory.list_available_models(&session).await.unwrap();

        assert_eq!(
            availability.remote_model_ids(),
            vec!["hy3".to_string(), "hy3-preview".to_string()]
        );
    }

    #[tokio::test]
    async fn catalog_openai_refresh_uses_account_model_listing() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer sk-openai-test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "object": "list",
                "data": [
                    {
                        "id": "gpt-5.6-sol",
                        "object": "model",
                        "created": 1_783_555_200_u64,
                        "owned_by": "system"
                    },
                    {
                        "id": "gpt-5.7",
                        "object": "model",
                        "created": 1_783_555_201_u64,
                        "owned_by": "system"
                    },
                    {
                        "id": "gpt-image-2",
                        "object": "model",
                        "created": 1_783_555_202_u64,
                        "owned_by": "system"
                    }
                ]
            })))
            .mount(&server)
            .await;

        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry.get("openai").expect("OpenAI API connection");
        let session = provider_session("sk-openai-test", &server.uri(), "gpt-5.6-sol");

        let availability = factory.list_available_models(&session).await.unwrap();

        assert_eq!(
            availability.remote_model_ids(),
            vec!["gpt-5.6-sol".to_string(), "gpt-5.7".to_string()]
        );
    }

    #[tokio::test]
    async fn catalog_openrouter_refresh_uses_native_ranked_metadata() {
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer sk-openrouter-test"))
            .and(query_param("output_modalities", "text"))
            .and(query_param("supported_parameters", "tools"))
            .and(query_param("sort", "most-popular"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "id": "openai/gpt-5.6-sol",
                    "name": "OpenAI: GPT-5.6 Sol",
                    "context_length": 1_050_000,
                    "architecture": {
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"],
                        "tokenizer": "GPT"
                    },
                    "supported_parameters": ["tools", "reasoning"],
                    "top_provider": {
                        "context_length": 1_048_576,
                        "max_completion_tokens": 131_072
                    },
                    "reasoning": {
                        "supported_efforts": ["high", "medium", "low"],
                        "default_effort": "medium",
                        "default_enabled": true,
                        "mandatory": false
                    },
                    "pricing": {
                        "prompt": "0.0000025",
                        "completion": "0.000015",
                        "overrides": [{
                            "min_prompt_tokens": 272000,
                            "prompt": "0.000005",
                            "completion": "0.0000225"
                        }]
                    }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry.get("openrouter").expect("OpenRouter connection");
        let session = provider_session(
            "sk-openrouter-test",
            &server.uri(),
            "openrouter/gpt-5.6-sol",
        );

        let availability = factory.list_available_models(&session).await.unwrap();

        assert_eq!(
            availability.remote_model_ids(),
            vec!["openai/gpt-5.6-sol".to_string()]
        );
        let model = &availability.models[0];
        assert_eq!(model.context_window, Some(1_048_576));
        assert_eq!(model.output_limit, Some(131_072));
        assert_eq!(model.token_counter, Some(TokenCounterKind::Tiktoken));
        assert_eq!(model.reasoning_codec, Some(ReasoningCodec::OpenRouter));
        assert_eq!(
            model.recommended_reasoning,
            Some(crate::provider::ReasoningSelection::Medium)
        );
        assert_eq!(model.pricing_tiers[0].minimum_input_tokens, 272_001);
    }

    #[tokio::test]
    async fn catalog_registry_zen_refresh_uses_live_models_endpoint() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/models"))
            .and(header("authorization", "Bearer sk-oc-test"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{
                    "data": [
                        {"id": "claude-opus-5"},
                        {"id": "ling-3.0-flash-free"}
                    ]
                }"#,
            ))
            .mount(&server)
            .await;
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let registry = crate::provider::ProviderRegistry::from_catalog(&catalog);
        let factory = registry
            .get("opencode-zen")
            .expect("catalog OpenCode Zen factory");
        let metadata = factory.metadata();
        assert_eq!(
            metadata.default_model.as_ref(),
            "opencode-zen/claude-sonnet-5"
        );
        assert!(metadata.capabilities.supports_prompt_cache);
        assert!(metadata.capabilities.usage_frame_is_stream_terminal);
        let session = provider_session("sk-oc-test", &server.uri(), "claude-opus-5");

        let availability = factory.list_available_models(&session).await.unwrap();

        assert_eq!(
            availability.remote_model_ids(),
            vec![
                "claude-opus-5".to_string(),
                "ling-3.0-flash-free".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn chat_stream_splits_inline_think_tags_into_reasoning() {
        use std::sync::Mutex;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        #[derive(Default)]
        struct RecordingSink {
            assistant: Mutex<String>,
            reasoning: Mutex<String>,
        }
        impl crate::output::OutputSink for RecordingSink {
            fn assistant_delta(&self, text: &str) {
                self.assistant.lock().unwrap().push_str(text);
            }
            fn reasoning_delta(&self, text: &str) {
                self.reasoning.lock().unwrap().push_str(text);
            }
        }

        // Reasoning emitted inline as <think>…</think> in the content channel,
        // split across stream frames, then the visible answer. The final frame
        // carries finish_reason, as every real server's does — a stream
        // without one is treated as truncated.
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"<think>weigh\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"ing</think>Done <think>literal example</think>\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("metadata id is a connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("opencode test model resolves");
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let sink = std::sync::Arc::new(RecordingSink::default());
        let response = provider
            .chat_stream(&[], &[], CancellationToken::new(), sink.clone())
            .await
            .expect("chat stream succeeds");

        assert_eq!(response.content, "Done <think>literal example</think>");
        assert_eq!(
            response.finish_reason(),
            Some(&crate::provider::FinishReason::Stop)
        );
        assert_eq!(response.reasoning_chars, "weighing".chars().count());
        assert_eq!(
            *sink.assistant.lock().unwrap(),
            "Done <think>literal example</think>"
        );
        assert_eq!(*sink.reasoning.lock().unwrap(), "weighing");
        let diagnostics = provider.take_last_request_diagnostics().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&diagnostics.serialized_body).unwrap(),
            provider.request_body(&[], &[]).unwrap()
        );
        assert_eq!(provider.take_last_request_diagnostics(), None);
    }

    #[tokio::test]
    async fn native_reasoning_preserves_literal_tags_in_content_and_followup_history() {
        use crate::provider::test_utils::RecordingSink;
        use crate::provider::test_utils::assistant_message;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // Native channels can be empty (thinking off) or carry text, and can
        // arrive with content in the same frame. All are answer boundaries.
        for (native, chunks, expected_content, expected_reasoning) in [
            (
                serde_json::json!({"reasoning_content":"native π", "content":"<thi"}),
                vec![serde_json::json!({"content":"nk>literal</think>"})],
                "<think>literal</think>",
                "native π",
            ),
            (
                serde_json::json!({"reasoning_content":"", "content":"<think>literal</think>"}),
                vec![],
                "<think>literal</think>",
                "",
            ),
            (
                serde_json::json!({"reasoning_summary":"native π", "content":"<think>literal</think>"}),
                vec![],
                "<think>literal</think>",
                "native π",
            ),
            (
                serde_json::json!({"reasoning_summary_text":"native π", "content":"<think>literal</think>"}),
                vec![],
                "<think>literal</think>",
                "native π",
            ),
            (
                serde_json::json!({"reasoning":"native π", "content":"<think>literal</think>"}),
                vec![],
                "<think>literal</think>",
                "native π",
            ),
            (
                serde_json::json!({"reasoning_details":[], "content":"<think>literal</think>"}),
                vec![],
                "<think>literal</think>",
                "",
            ),
            (
                serde_json::json!({"content":"<thi"}),
                vec![
                    serde_json::json!({"reasoning_content":"native π", "content":"nk>literal</think>"}),
                ],
                "<think>literal</think>",
                "native π",
            ),
            (
                serde_json::json!({"reasoning_content":null, "reasoning_details":null, "content":"<think>genuine</think>answer"}),
                vec![],
                "answer",
                "genuine",
            ),
        ] {
            let server = MockServer::start().await;
            let mut sse = format!(
                "data: {}\n\n",
                serde_json::json!({"choices":[{"delta":native}]})
            );
            for delta in chunks {
                sse.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[{"delta":delta}]})
                ));
            }
            sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_string(sse))
                .mount(&server)
                .await;
            let session = provider_session("test", &server.uri(), "qwen3.8-max");
            let provider = loopback_opencode_provider(&session);
            let sink = std::sync::Arc::new(RecordingSink::default());

            let response = provider
                .chat_stream(&[], &[], CancellationToken::new(), sink.clone())
                .await
                .unwrap();

            assert_eq!(response.content, expected_content);
            assert_eq!(sink.assistant_deltas().concat(), response.content);
            assert_eq!(response.reasoning_chars, expected_reasoning.chars().count());
            assert_eq!(sink.reasoning_deltas().concat(), expected_reasoning);
            let followup = provider
                .preview_request(&[assistant_message(&response.content)], &[])
                .unwrap();
            assert_eq!(followup.body["messages"][0]["content"], response.content);
        }
    }

    #[tokio::test]
    async fn known_native_codecs_preserve_leading_literal_tags_without_a_reasoning_frame() {
        use crate::provider::test_utils::RecordingSink;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string(
            "data: {\"choices\":[{\"delta\":{\"content\":\"<think>literal</think>\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
        )).mount(&server).await;
        for codec in [
            ReasoningCodec::OpenAiChatCompletions,
            ReasoningCodec::OpenRouter,
            ReasoningCodec::MistralChatCompletions,
            ReasoningCodec::Hunyuan,
        ] {
            let session = provider_session("test", &server.uri(), "qwen3.8-max");
            let mut provider = loopback_opencode_provider(&session);
            provider.reasoning_codec = codec;
            let sink = std::sync::Arc::new(RecordingSink::default());
            let response = provider
                .chat_stream(&[], &[], CancellationToken::new(), sink.clone())
                .await
                .unwrap();
            assert_eq!(response.content, "<think>literal</think>", "{codec:?}");
            assert_eq!(sink.assistant_deltas().concat(), response.content);
            assert!(sink.reasoning_deltas().is_empty(), "{codec:?}");
        }
    }

    #[tokio::test]
    async fn buffered_inline_reasoning_tail_is_replayed_exactly_with_its_tool_turn() {
        use crate::provider::test_utils::RecordingSink;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let sse = [
            serde_json::json!({"choices":[{"delta":{"content":"<think>trace π</thi"}}]}),
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"tail-call","function":{"name":"read","arguments":"{}"}}]}}]}),
            serde_json::json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ].into_iter().map(|frame| format!("data: {frame}\n\n")).collect::<String>();
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .expect(1)
            .mount(&server)
            .await;
        let session = provider_session("test", &server.uri(), "qwen3.8-max");
        let mut provider = loopback_opencode_provider(&session);
        provider.echoes_reasoning_content = true;
        let sink = std::sync::Arc::new(RecordingSink::default());

        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[sample_tool()],
                &response_id,
                CancellationToken::new(),
                sink.clone(),
            )
            .await
            .unwrap();

        assert_eq!(response.tool_calls.len(), 1);
        assert!(response.content.is_empty());
        assert_eq!(sink.reasoning_deltas().concat(), "trace π</thi");
        assert_eq!(response.reasoning_chars, "trace π</thi".chars().count());
        let call = &response.tool_calls[0];
        let history = [
            tool_call_message(&call.id, &call.name, &call.arguments),
            tool_result_message(&call.id, "result"),
        ];
        let body = provider
            .replay_body_for_test(
                &history,
                &[sample_tool()],
                std::slice::from_ref(&response_id),
            )
            .unwrap();
        assert_eq!(body["messages"][0]["reasoning_content"], "trace π</thi");
    }

    #[tokio::test]
    async fn plain_native_traces_follow_response_identity_after_provider_rebuild() {
        use crate::provider::test_utils::{RecordingSink, assistant_message, user_message};
        use crate::provider::{NativeReplayStore, ProviderRequestContext, ResponseId};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let count = Arc::new(AtomicUsize::new(0));
        Mock::given(method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                let trace = format!("native trace {} π", count.fetch_add(1, Ordering::SeqCst));
                let frame = serde_json::json!({"choices":[{"delta":{
                "reasoning_content":trace,"content":"same answer"},"finish_reason":"stop"}]});
                ResponseTemplate::new(200)
                    .set_body_string(format!("data: {frame}\n\ndata: [DONE]\n\n"))
            })
            .expect(2)
            .mount(&server)
            .await;
        let session = provider_session("test", &server.uri(), "deepseek-v4-flash");
        let store = NativeReplayStore::default();
        let mut provider = loopback_opencode_provider(&session);
        provider.echoes_reasoning_content = true;
        provider.set_native_replay_store(store.clone());
        let old = ResponseId::new();
        let first = provider
            .chat_stream_with_context(
                &[],
                &[sample_tool()],
                crate::provider::ProviderRequestOptions::default(),
                &ProviderRequestContext {
                    assistant_response_ids: Some(vec![]),
                    response_id: Some(old.clone()),
                },
                CancellationToken::new(),
                Arc::new(RecordingSink::default()),
            )
            .await
            .unwrap();
        assert_eq!(store.snapshot().len(), 1);
        let bytes = serde_json::to_vec(&store.snapshot()).unwrap();
        let restored = NativeReplayStore::default();
        restored
            .restore(
                &serde_json::from_slice::<Vec<crate::provider::NativeReplayRecord>>(&bytes)
                    .unwrap(),
            )
            .unwrap();
        let mut rebuilt = loopback_opencode_provider(&session);
        rebuilt.echoes_reasoning_content = true;
        rebuilt.set_native_replay_store(restored.clone());
        let recent = ResponseId::new();
        let second = rebuilt
            .chat_stream_with_context(
                &[
                    assistant_message(&first.content),
                    user_message("next human turn"),
                ],
                &[sample_tool()],
                crate::provider::ProviderRequestOptions::default(),
                &ProviderRequestContext {
                    assistant_response_ids: Some(vec![Some(old.clone())]),
                    response_id: Some(recent.clone()),
                },
                CancellationToken::new(),
                Arc::new(RecordingSink::default()),
            )
            .await
            .unwrap();
        assert_eq!(first.content, second.content);
        let requests = server.received_requests().await.unwrap();
        let sent: Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(sent["messages"][0]["reasoning_content"], "native trace 0 π");
        let encoded = serde_json::to_string(&sent).unwrap();
        assert!(!encoded.contains(serde_json::to_value(&old).unwrap().as_str().unwrap()));
        for (id, expected) in [
            (Some(old), "native trace 0 π"),
            (Some(recent), "native trace 1 π"),
            (None, ""),
        ] {
            let body = rebuilt
                .request_body_with_context(
                    &[assistant_message("same answer")],
                    &[sample_tool()],
                    rebuilt.reasoning,
                    &ProviderRequestContext {
                        assistant_response_ids: Some(vec![id]),
                        response_id: None,
                    },
                )
                .unwrap();
            assert_eq!(body["messages"][0]["reasoning_content"], expected);
        }
        let mut different_model =
            loopback_opencode_provider(&provider_session("test", &server.uri(), "another-model"));
        different_model.echoes_reasoning_content = true;
        different_model.set_native_replay_store(restored.clone());
        let body = different_model
            .request_body_with_context(
                &[assistant_message("same answer")],
                &[sample_tool()],
                different_model.reasoning,
                &ProviderRequestContext {
                    assistant_response_ids: Some(vec![Some(
                        restored.snapshot()[0].response_id.clone(),
                    )]),
                    response_id: None,
                },
            )
            .unwrap();
        assert!(body["messages"][0].get("reasoning_content").is_none());
    }

    #[tokio::test]
    async fn native_replay_capture_is_independent_of_summary_display_and_empty_fields() {
        use crate::provider::test_utils::{RecordingSink, assistant_message};
        use crate::provider::{ProviderRequestContext, ResponseId};
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for (codec, echo, delta, expected_fields, displayed) in [
            (
                ReasoningCodec::OpenAiCompatible,
                true,
                serde_json::json!({"reasoning_summary":"short summary", "reasoning_content":"full trace π", "content":"answer"}),
                serde_json::json!({"reasoning_content":"full trace π"}),
                "short summary",
            ),
            (
                ReasoningCodec::OpenRouter,
                false,
                serde_json::json!({"reasoning_details":[], "reasoning":"legacy π", "content":"answer"}),
                serde_json::json!({"reasoning_details":[], "reasoning":"legacy π"}),
                "legacy π",
            ),
            (
                ReasoningCodec::OpenRouter,
                false,
                serde_json::json!({"reasoning_details":[{"type":"reasoning.encrypted", "data":"opaque=="}], "reasoning":"legacy π", "content":"answer"}),
                serde_json::json!({"reasoning_details":[{"type":"reasoning.encrypted", "data":"opaque=="}], "reasoning":"legacy π"}),
                "",
            ),
            (
                ReasoningCodec::OpenRouter,
                false,
                serde_json::json!({"reasoning_details":[], "reasoning":"", "content":"answer"}),
                serde_json::json!({"reasoning_details":[], "reasoning":""}),
                "",
            ),
        ] {
            let server = MockServer::start().await;
            let frame = serde_json::json!({"choices":[{"delta":delta,"finish_reason":"stop"}]});
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string(format!("data: {frame}\n\ndata: [DONE]\n\n")),
                )
                .expect(1)
                .mount(&server)
                .await;
            let mut provider =
                loopback_opencode_provider(&provider_session("test", &server.uri(), "test-model"));
            provider.reasoning_codec = codec;
            provider.echoes_reasoning_content = echo;
            let response_id = ResponseId::new();
            let sink = std::sync::Arc::new(RecordingSink::default());
            let response = provider
                .chat_stream_with_context(
                    &[],
                    &[sample_tool()],
                    crate::provider::ProviderRequestOptions::default(),
                    &ProviderRequestContext {
                        assistant_response_ids: Some(vec![]),
                        response_id: Some(response_id.clone()),
                    },
                    CancellationToken::new(),
                    sink.clone(),
                )
                .await
                .unwrap();
            assert_eq!(sink.reasoning_deltas().concat(), displayed);
            assert_eq!(response.reasoning_chars, displayed.chars().count());
            let body = provider
                .request_body_with_context(
                    &[assistant_message(&response.content)],
                    &[sample_tool()],
                    provider.reasoning,
                    &ProviderRequestContext {
                        assistant_response_ids: Some(vec![Some(response_id)]),
                        response_id: None,
                    },
                )
                .unwrap();
            for (key, value) in expected_fields.as_object().unwrap() {
                assert_eq!(&body["messages"][0][key], value, "{codec:?}: {key}");
            }
        }
    }

    #[tokio::test]
    async fn incomplete_native_responses_never_register_reusable_payloads() {
        use crate::provider::test_utils::RecordingSink;
        use crate::provider::{NativeReplayStore, ProviderRequestContext, ResponseId};
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"partial\",\"content\":\"unfinished\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n"
        )).expect(1).mount(&server).await;
        let store = NativeReplayStore::default();
        let mut provider = loopback_opencode_provider(&provider_session(
            "test",
            &server.uri(),
            "deepseek-v4-flash",
        ));
        provider.echoes_reasoning_content = true;
        provider.set_native_replay_store(store.clone());
        let response = provider
            .chat_stream_with_context(
                &[],
                &[],
                crate::provider::ProviderRequestOptions::default(),
                &ProviderRequestContext {
                    assistant_response_ids: Some(vec![]),
                    response_id: Some(ResponseId::new()),
                },
                CancellationToken::new(),
                std::sync::Arc::new(RecordingSink::default()),
            )
            .await
            .unwrap();
        assert_eq!(
            response.finish_reason(),
            Some(&crate::provider::FinishReason::Length)
        );
        assert!(store.snapshot().is_empty());
    }

    #[tokio::test]
    async fn mistral_structured_thinking_is_streamed_and_replayed_exactly() {
        use std::sync::Mutex;
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        #[derive(Default)]
        struct RecordingSink {
            assistant: Mutex<String>,
            reasoning: Mutex<String>,
        }
        impl crate::output::OutputSink for RecordingSink {
            fn assistant_delta(&self, text: &str) {
                self.assistant.lock().unwrap().push_str(text);
            }
            fn reasoning_delta(&self, text: &str) {
                self.reasoning.lock().unwrap().push_str(text);
            }
        }

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"inspect \"}],\"p\":\"opaque-a\"}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"carefully\"}],\"p\":\"opaque-b\"},{\"type\":\"text\",\"text\":\"Answer\"}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" done\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("mistral-key", &server.uri(), "mistral-medium-latest");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = "mistral".parse().unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, "mistral/mistral-medium-latest")
            .unwrap();
        let mut target = resolved.run_target(
            server.uri().into(),
            crate::provider::ReasoningSelection::High,
        );
        target.endpoint_path = Some("chat/completions".into());
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            "mistral",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );

        let sink = std::sync::Arc::new(RecordingSink::default());
        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[],
                &response_id,
                CancellationToken::new(),
                sink.clone(),
            )
            .await
            .unwrap();

        assert_eq!(response.content, "Answer done");
        assert_eq!(
            response.reasoning_chars,
            "inspect carefully".chars().count()
        );
        assert_eq!(*sink.assistant.lock().unwrap(), "Answer done");
        assert_eq!(*sink.reasoning.lock().unwrap(), "inspect carefully");

        let assistant = ChatCompletionRequestMessage::Assistant(
            async_openai::types::chat::ChatCompletionRequestAssistantMessageArgs::default()
                .content(response.content.as_str())
                .build()
                .unwrap(),
        );
        let body = provider
            .replay_body_for_test(&[assistant], &[], std::slice::from_ref(&response_id))
            .unwrap();
        assert_eq!(body["reasoning_effort"], serde_json::json!("high"));
        assert_eq!(body["max_tokens"], serde_json::json!(32_000));
        assert!(body.get("max_completion_tokens").is_none());
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([
                {
                    "type": "thinking",
                    "thinking": [{"type": "text", "text": "inspect "}],
                    "p": "opaque-a"
                },
                {
                    "type": "thinking",
                    "thinking": [{"type": "text", "text": "carefully"}],
                    "p": "opaque-b"
                },
                {"type": "text", "text": "Answer done"}
            ])
        );
    }

    #[tokio::test]
    async fn mistral_tool_round_replays_thinking_by_call_id() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"use the tool\"}],\"p\":\"opaque-tool\"}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("mistral-key", &server.uri(), "mistral-medium-latest");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = "mistral".parse().unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, "mistral/mistral-medium-latest")
            .unwrap();
        let mut target = resolved.run_target(
            server.uri().into(),
            crate::provider::ReasoningSelection::High,
        );
        target.endpoint_path = Some("chat/completions".into());
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            "mistral",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        );

        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[],
                &response_id,
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();
        crate::provider::test_utils::assert_tool_call_identity(
            &provider,
            &response.tool_calls[0],
            "call_1",
        );

        let history = [
            tool_call_message(
                &response.tool_calls[0].id,
                "read",
                "{\"path\":\"Cargo.toml\"}",
            ),
            tool_result_message(&response.tool_calls[0].id, "contents"),
        ];
        let body = provider
            .replay_body_for_test(&history, &[], std::slice::from_ref(&response_id))
            .unwrap();

        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([{
                "type": "thinking",
                "thinking": [{"type": "text", "text": "use the tool"}],
                "p": "opaque-tool"
            }])
        );
    }

    #[tokio::test]
    async fn openrouter_reasoning_details_are_streamed_and_replayed_exactly() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let first_detail = serde_json::json!({
            "type": "reasoning.text",
            "text": "inspect ",
            "signature": "signed-a",
            "id": "reasoning-1",
            "format": "anthropic-claude-v1",
            "index": 0
        });
        let encrypted_detail = serde_json::json!({
            "type": "reasoning.encrypted",
            "data": "opaque-encrypted-payload",
            "id": "reasoning-2",
            "format": "anthropic-claude-v1",
            "index": 1
        });
        let summary_detail = serde_json::json!({
            "type": "reasoning.summary",
            "summary": "the project",
            "id": "reasoning-3",
            "format": "anthropic-claude-v1",
            "index": 2
        });
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: \
             {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_1\",\
             \"function\":{{\"name\":\"read\",\"arguments\":\"{{\\\"path\\\":\\\"Cargo.toml\\\"}}\"}}}}]}}}}]}}\n\n\
             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
             data: [DONE]\n\n",
            serde_json::json!({
                "choices": [{"delta": {
                    "reasoning": "inspect ",
                    "reasoning_details": [first_detail]
                }}]
            }),
            serde_json::json!({
                "choices": [{"delta": {
                    "reasoning": "the project",
                    "reasoning_details": [encrypted_detail, summary_detail]
                }}]
            })
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = "openrouter".parse().unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, "openrouter/gpt-5.6-sol")
            .unwrap();
        let mut session =
            provider_session("openrouter-key", &server.uri(), "openrouter/gpt-5.6-sol");
        session.reasoning = crate::provider::ReasoningSelection::High;
        let mut target = resolved.run_target(server.uri().into(), session.reasoning);
        target.endpoint_path = Some("chat/completions".into());
        // Select the wire codec and effort explicitly: this replay fixture's
        // synthetic model need not have reasoning metadata in the catalog.
        target.reasoning_codec = ReasoningCodec::OpenRouter;
        target.reasoning = crate::provider::ReasoningSelection::High;
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            "openrouter",
            &session,
            &target,
            ApiKeyPolicy::Required,
            CACHING,
        )
        .with_test_http_client();

        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[],
                &response_id,
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();
        assert_eq!(
            response.reasoning_chars,
            "inspect the project".chars().count(),
            "legacy reasoning alongside details must not be displayed twice"
        );
        crate::provider::test_utils::assert_tool_call_identity(
            &provider,
            &response.tool_calls[0],
            "call_1",
        );

        let history = [
            tool_call_message(
                &response.tool_calls[0].id,
                "read",
                "{\"path\":\"Cargo.toml\"}",
            ),
            tool_result_message(&response.tool_calls[0].id, "contents"),
        ];
        let body = provider
            .replay_body_for_test(&history, &[], std::slice::from_ref(&response_id))
            .unwrap();

        assert_eq!(
            body["reasoning"],
            serde_json::json!({"effort": "high"}),
            "the OpenRouter unified reasoning envelope reaches the wire"
        );
        assert!(
            body.get("prompt_cache_key")
                .and_then(Value::as_str)
                .is_some_and(|key| !key.is_empty())
        );
        assert_eq!(
            body["messages"][0]["reasoning_details"],
            serde_json::json!([first_detail, encrypted_detail, summary_detail])
        );
        assert_eq!(body["messages"][0]["reasoning"], "inspect the project");
        assert!(body["messages"][0].get("reasoning_content").is_none());
    }

    #[tokio::test]
    async fn chat_stream_reassembles_fragmented_tool_call_fields() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"re\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"ad\",\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .unwrap();
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let response = provider
            .chat_stream(
                &[],
                &[],
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();

        assert_eq!(response.tool_calls.len(), 1);
        crate::provider::test_utils::assert_tool_call_identity(
            &provider,
            &response.tool_calls[0],
            "call_1",
        );
        assert_eq!(response.tool_calls[0].name, "read");
        assert_eq!(
            response.tool_calls[0].arguments,
            "{\"path\":\"Cargo.toml\"}"
        );
    }

    #[tokio::test]
    async fn native_reasoning_is_replayed_with_its_tool_call_turn() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"inspect \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"the file\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-test", &server.uri(), "qwen3.8-max");
        let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
        let connection_id = OPENCODE_METADATA.id.parse().unwrap();
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .unwrap();
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_reasoning_content_echo(),
        );

        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[],
                &response_id,
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();
        crate::provider::test_utils::assert_tool_call_identity(
            &provider,
            &response.tool_calls[0],
            "call_1",
        );

        let history = [
            tool_call_message(
                &response.tool_calls[0].id,
                "read",
                "{\"path\":\"Cargo.toml\"}",
            ),
            crate::provider::test_utils::tool_result_message(
                &response.tool_calls[0].id,
                "contents",
            ),
        ];
        let body = provider
            .replay_body_for_test(&history, &[], std::slice::from_ref(&response_id))
            .unwrap();
        assert_eq!(
            body["messages"][0]["reasoning_content"],
            serde_json::json!("inspect the file")
        );
    }

    #[tokio::test]
    async fn provider_tool_call_extra_content_is_replayed_with_its_turn() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"},\"extra_content\":{\"google\":{\"thought_signature\":\"encrypted-signature\"}}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-test", &server.uri(), "gemini-3.6-flash");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let response_id = crate::provider::ResponseId::new();
        let response = provider
            .chat_stream_for_replay_test(
                &[],
                &[],
                &response_id,
                CancellationToken::new(),
                std::sync::Arc::new(crate::output::StdoutSink),
            )
            .await
            .unwrap();
        crate::provider::test_utils::assert_tool_call_identity(
            &provider,
            &response.tool_calls[0],
            "call_1",
        );

        let history = [
            tool_call_message(
                &response.tool_calls[0].id,
                "read",
                "{\"path\":\"Cargo.toml\"}",
            ),
            crate::provider::test_utils::tool_result_message(
                &response.tool_calls[0].id,
                "contents",
            ),
        ];
        let body = provider
            .replay_body_for_test(&history, &[], std::slice::from_ref(&response_id))
            .unwrap();
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call_1");
        assert_eq!(body["messages"][1]["tool_call_id"], "call_1");
        assert_eq!(
            body["messages"][0]["tool_calls"][0]["extra_content"],
            serde_json::json!({
                "google": {"thought_signature": "encrypted-signature"}
            })
        );
    }

    #[tokio::test]
    async fn repeated_wire_ids_preserve_each_turns_reasoning_and_signature() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let session = provider_session("sk-test", &server.uri(), "qwen3.8-max");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_reasoning_content_echo(),
        );
        let mut history = Vec::new();
        let mut canonical_ids = Vec::new();
        let mut response_ids = Vec::new();
        for turn in ["first", "second"] {
            server.reset().await;
            let delta = serde_json::json!({"choices":[{"delta":{
                "reasoning_content": format!("reasoning-{turn}"),
                "tool_calls":[{"index":0,"id":"repeated","function":{"name":"read","arguments":"{}"},
                    "extra_content":{"google":{"thought_signature":format!("signature-{turn}")}}}]
            }}]});
            let terminal =
                serde_json::json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]});
            let sse = format!("data: {delta}\n\ndata: {terminal}\n\ndata: [DONE]\n\n");
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_string(sse))
                .mount(&server)
                .await;
            let response_id = crate::provider::ResponseId::new();
            let response = provider
                .chat_stream_with_context(
                    &history,
                    &[],
                    crate::provider::ProviderRequestOptions::default(),
                    &crate::provider::ProviderRequestContext {
                        assistant_response_ids: Some(
                            response_ids.iter().cloned().map(Some).collect(),
                        ),
                        response_id: Some(response_id.clone()),
                    },
                    CancellationToken::new(),
                    std::sync::Arc::new(crate::output::StdoutSink),
                )
                .await
                .unwrap();
            let call = &response.tool_calls[0];
            canonical_ids.push(call.id.clone());
            response_ids.push(response_id);
            history.push(tool_call_message(&call.id, &call.name, &call.arguments));
            history.push(tool_result_message(&call.id, turn));
        }
        assert_ne!(canonical_ids[0], canonical_ids[1]);
        let body = provider
            .replay_body_for_test(&history, &[], &response_ids)
            .unwrap();
        assert_eq!(
            body,
            provider
                .replay_body_for_test(&history, &[], &response_ids)
                .unwrap(),
            "stable replay body"
        );
        for (index, turn) in [(0, "first"), (2, "second")] {
            let assistant = &body["messages"][index];
            assert_eq!(assistant["reasoning_content"], format!("reasoning-{turn}"));
            assert_eq!(
                assistant["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
                format!("signature-{turn}")
            );
            assert_eq!(assistant["tool_calls"][0]["id"], "repeated");
            assert_eq!(body["messages"][index + 1]["tool_call_id"], "repeated");
        }
        let sent: Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(sent["messages"][0]["reasoning_content"], "reasoning-first");
        assert_eq!(
            sent["messages"][0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "signature-first"
        );
    }

    #[test]
    fn request_deduplication_preserves_signed_ids_and_later_original_suffixes() {
        let mut body = serde_json::json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"x"},{"id":"x"},{"id":"x-dup2"}]},
            {"role":"tool","tool_call_id":"x"},
            {"role":"tool","tool_call_id":"x"},
            {"role":"tool","tool_call_id":"x-dup2"},
            {"role":"assistant","tool_calls":[{"id":"signed","extra_content":{"signature":"opaque"}}]},
            {"role":"tool","tool_call_id":"signed"},
            {"role":"assistant","tool_calls":[{"id":"signed","extra_content":{"signature":"second"}}]},
            {"role":"tool","tool_call_id":"signed"}
        ]});
        dedupe_request_tool_call_ids(&mut body);
        assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "x");
        assert_eq!(body["messages"][0]["tool_calls"][1]["id"], "x-dup3");
        assert_eq!(body["messages"][0]["tool_calls"][2]["id"], "x-dup2");
        assert_eq!(body["messages"][2]["tool_call_id"], "x-dup3");
        for index in [4, 6] {
            assert_eq!(body["messages"][index]["tool_calls"][0]["id"], "signed");
        }
        for index in [5, 7] {
            assert_eq!(body["messages"][index]["tool_call_id"], "signed");
        }
    }

    #[tokio::test]
    async fn benign_error_and_non_json_frames_do_not_fail_the_stream() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        // A non-JSON keepalive line, a normal chunk that also carries a benign
        // `"error": false`, and a `[DONE]` with a stray trailing space — none of
        // these may be mistaken for a malformed/error frame and fail the turn.
        let sse = concat!(
            "data: keep-alive\n\n",
            "data: {\"error\":false,\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" there\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE] \n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("metadata id is a connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("opencode test model resolves");
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let sink: crate::output::SharedSink = std::sync::Arc::new(crate::output::StdoutSink);
        let response = provider
            .chat_stream(&[], &[], CancellationToken::new(), sink)
            .await
            .expect("benign non-JSON / falsy-error frames must not fail the stream");
        assert_eq!(response.content, "Hi there");
    }

    /// GLM streamed ~53k tokens of reasoning, the connection
    /// dropped at a frame boundary, and the empty remainder was returned as a
    /// clean success — the agent run then "completed" with nothing. A stream
    /// that ends without a finish_reason or usage frame must surface as a
    /// retryable transport error, never as a successful empty turn.
    #[tokio::test]
    async fn stream_without_finish_reason_or_usage_is_a_retryable_error() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking hard\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"still thinking\"}}]}\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("metadata id is a connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("opencode test model resolves");
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let sink: crate::output::SharedSink = std::sync::Arc::new(crate::output::StdoutSink);
        let error = provider
            .chat_stream(&[], &[], CancellationToken::new(), sink)
            .await
            .expect_err("a stream that never completes must not return a clean response");
        assert!(
            error.is_retryable(),
            "truncated stream must be retryable: {error}"
        );
    }

    /// The mirror image of `usage_frame_without_finish_reason_is_a_retryable_error`:
    /// on a backend that never sends `finish_reason` (OpenCode Zen's gpt-5.x and
    /// claude-opus-4-8 close on a usage frame plus a cost frame), the usage frame
    /// IS the terminal signal, and the turn — tool calls included — must survive.
    #[tokio::test]
    async fn usage_frame_ends_the_stream_when_the_backend_declares_it() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Reading it.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\
             \"function\":{\"name\":\"bash\",\"arguments\":\"{}\"}}]}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n",
            "data: {\"choices\":[],\"cost\":\"0.00014700\"}\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let target = crate::provider::fallback_run_target(&OPENCODE_METADATA, &session);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN.with_usage_frame_stream_terminal(),
        );

        let sink: crate::output::SharedSink = std::sync::Arc::new(crate::output::StdoutSink);
        let response = provider
            .chat_stream(&[], &[], CancellationToken::new(), sink)
            .await
            .expect("a usage-terminated stream is complete on backends that end that way");
        assert_eq!(response.content, "Reading it.");
        assert_eq!(response.tool_calls.len(), 1, "tool calls survive the turn");
        assert_eq!(
            response.terminal,
            crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::ToolCalls),
            "with no finish_reason on the wire, infer it from the streamed tool calls",
        );
    }

    #[tokio::test]
    async fn usage_frame_without_finish_reason_is_a_retryable_error() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3}}\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(sse))
            .mount(&server)
            .await;

        let session = provider_session("sk-oc-test", &server.uri(), "qwen3.8-max");
        let catalog =
            crate::model_catalog::ModelCatalog::load_builtin().expect("built-in catalog loads");
        let connection_id = OPENCODE_METADATA
            .id
            .parse::<crate::model_catalog::ConnectionId>()
            .expect("metadata id is a connection id");
        let resolved = catalog
            .resolve_connection_model(&connection_id, &session.model)
            .expect("opencode test model resolves");
        let target = resolved.run_target(server.uri().into(), session.reasoning);
        let provider = OpenAiCompatibleProvider::with_api_key_policy(
            OPENCODE_METADATA.id.as_ref(),
            &session,
            &target,
            ApiKeyPolicy::Required,
            PLAIN,
        );

        let output: crate::output::SharedSink = std::sync::Arc::new(crate::output::StdoutSink);
        let error = provider
            .chat_stream(&[], &[], CancellationToken::new(), output)
            .await
            .expect_err("usage is accounting data, not a terminal event");
        assert!(error.is_retryable());
    }

    #[tokio::test]
    async fn authorize_from_env_reads_key() {
        crate::util::test_env::with_var_async("OPENCODE_API_KEY", Some("sk-oc-env"), async {
            let outcome = OpenCodeFactory.authorize(AuthInput::FromEnv).await.unwrap();
            assert_eq!(outcome.api_key, "sk-oc-env");
        })
        .await;
    }

    #[tokio::test]
    async fn authorize_accepts_pasted_key() {
        let outcome = OpenCodeFactory
            .authorize(AuthInput::ApiKey {
                api_key: "sk-oc-pasted".to_string(),
                persistence: crate::session::CredentialPersistence::File,
                base_url: None,
            })
            .await
            .unwrap();
        assert_eq!(outcome.api_key, "sk-oc-pasted");
    }

    #[tokio::test]
    async fn authorize_rejects_empty_pasted_key() {
        let result = OpenCodeFactory
            .authorize(AuthInput::ApiKey {
                api_key: "   ".to_string(),
                persistence: crate::session::CredentialPersistence::File,
                base_url: None,
            })
            .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn authorize_rejects_codex_cache_input() {
        let result = OpenCodeFactory.authorize(AuthInput::FromCodexCache).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn is_authorized_checks_api_key_presence() {
        let factory = OpenCodeFactory;
        let session = provider_session(
            "",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "qwen3.8-max",
        );
        assert!(!factory.is_authorized(&session));
        let session = provider_session(
            "sk-oc",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "qwen3.8-max",
        );
        assert!(factory.is_authorized(&session));
    }

    #[tokio::test]
    async fn clear_authorization_wipes_api_key() {
        let factory = OpenCodeFactory;
        let mut session = provider_session(
            "sk-oc",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "qwen3.8-max",
        );
        factory.clear_authorization(&mut session);
        assert!(session.api_key.is_empty());
    }

    #[tokio::test]
    async fn ensure_authorized_bails_on_empty_credentials() {
        let session = provider_session(
            "",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "deepseek-v4.1-flash",
        );
        let provider = resolved_opencode_provider(&session);
        let result = provider.ensure_authorized();
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn chat_stream_classifies_missing_credentials_as_configuration_failure() {
        let session = provider_session(
            "",
            OPENCODE_METADATA.default_base_url.as_ref(),
            "deepseek-v4.1-flash",
        );
        let provider = resolved_opencode_provider(&session);
        let output: crate::output::SharedSink = std::sync::Arc::new(crate::output::StdoutSink);

        let error = provider
            .chat_stream(&[], &[], CancellationToken::new(), output)
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            crate::provider::ProviderFailure::Configuration { .. }
        ));
        assert!(!error.is_retryable());
    }
}
