pub(crate) mod anthropic;
mod auth;
pub(crate) mod codex;
mod discovery;
mod endpoint;
mod metadata;
pub(crate) mod minimax_coding_plan;
mod native_replay;
mod openai_catalog;
pub(crate) mod opencode;
mod prepared;
mod reasoning;
mod registry;
mod request_preview;
pub(crate) mod settings;
mod sse;
mod streaming;
#[cfg(test)]
pub(crate) mod test_utils;
mod think_tags;
mod thinking_binding;
mod token;
mod tool_call_identity;
mod tool_calls;
pub(crate) mod transform;
mod usage;

pub use auth::{AuthInput, AuthorizeOutcome};
pub(crate) use codex::codex_cached_authorization;
pub(crate) use discovery::{DetectedServer, detect_server, fetch_models_with_discovery};
pub(crate) use endpoint::{
    is_local_endpoint_url, normalize_anthropic_compatible_base_url,
    normalize_openai_compatible_base_url,
};
pub use metadata::{
    ANTHROPIC_PARAMETERS, AuthRequirement, CODEX_REASONING, DEFAULT_CONTEXT_WINDOW_TOKENS,
    NO_PARAMETERS, NO_REASONING, ParameterPreview, Protocol, ProviderCapabilities,
    ProviderMetadata, ReasoningEffort, ReasoningOption, ReasoningSelection,
};
pub use native_replay::{
    AnthropicNativeReplay, AnthropicReplaySettings, ChatNativeReplay, CodexNativeReplay,
    NativeBudgetAttribution, NativeBudgetEvidence, NativeReplayPayload, NativeReplayRecord,
    NativeReplayStore, NativeToolFunction, ProviderRequestContext, ResponseId,
};
pub use prepared::PreparedProviderRequest;
pub(crate) use reasoning::ReasoningCodec;
pub use registry::ProviderRegistry;
pub use request_preview::{
    ProviderRequestDiagnostics, ProviderRequestPreview, ProviderWireSection, WireCacheHint,
};
pub(crate) use request_preview::{
    WireField, annotate_cache_control_sections, wire_sections_from_body,
};
pub(crate) use token::PromptEstimatorCacheKey;
pub use token::{
    EstimateConfidence, ModelPricing, ModelPricingSchedule, ModelPricingTier, PromptEstimate,
    PromptEstimator, TokenCounterKind, UtcPricingWindow,
};
pub(crate) use tool_call_identity::tool_call_scope;
pub use tool_call_identity::{ToolCallIdentity, ToolCallIdentityStore};

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use anyhow::Result;
use async_openai::types::chat::{ChatCompletionRequestMessage, ChatCompletionTool};
use async_trait::async_trait;
#[cfg(test)]
use serde_json::json;
use thiserror::Error;

use crate::model_catalog::{LiveModelAvailability, RunTarget, TransportProtocol};
use crate::output::SharedSink;
use crate::session::ProviderSession;

/// How volatile project state is represented in an agent conversation.
///
/// This is provider-specific because the cache contracts differ: compatible
/// providers retain their established mutable system tail by default, while
/// explicitly selected automatic-cache routes use exact append-only input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectStateCacheStrategy {
    /// Preserve Bonsai's established provider behavior: update volatile state
    /// in system message zero and let the transport place its cache breakpoint.
    #[default]
    MutableSystemTail,
    /// Store changed state as immutable named user messages so every previous
    /// automatic-cache request remains an exact prefix of the next input.
    AppendOnlyHistory,
}

/// Metadata for every built-in provider — the single source of truth for
/// defaults and env-var names that session normalization consumes. Kept in
/// registration order; a test asserts it matches the registry's factories.
pub(crate) fn all_metadata() -> [&'static ProviderMetadata; 4] {
    [
        &opencode::OPENCODE_METADATA,
        &codex::CODEX_METADATA,
        &anthropic::ANTHROPIC_METADATA,
        &minimax_coding_plan::MINIMAX_CODING_PLAN_METADATA,
    ]
}

/// Look up a provider's metadata by id (case-insensitive), if built in.
pub(crate) fn metadata_for(id: &str) -> Option<&'static ProviderMetadata> {
    all_metadata().into_iter().find(|meta| meta.is_known_id(id))
}

/// Normalized provider error class, independent of the wire protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProviderErrorCode {
    Authentication,
    Permission,
    NotFound,
    InvalidRequest,
    RateLimit,
    Quota,
    Overloaded,
    Server,
    Unknown,
}

impl ProviderErrorCode {
    pub(crate) fn from_provider_fields(error_type: Option<&str>, error_code: Option<&str>) -> Self {
        [error_code, error_type]
            .into_iter()
            .flatten()
            .find_map(|value| match value {
                "invalid_api_key" | "authentication_error" => Some(Self::Authentication),
                "permission_error" => Some(Self::Permission),
                "model_not_found" | "not_found_error" => Some(Self::NotFound),
                "invalid_request_error" => Some(Self::InvalidRequest),
                "rate_limit_error" | "rate_limit_exceeded" | "rate_limited" => {
                    Some(Self::RateLimit)
                }
                "insufficient_quota" => Some(Self::Quota),
                "overloaded_error" => Some(Self::Overloaded),
                "api_error" | "internal_server_error" | "server_error" => Some(Self::Server),
                _ => None,
            })
            .unwrap_or(Self::Unknown)
    }

    pub(crate) const fn from_status(status: u16) -> Self {
        match status {
            401 => Self::Authentication,
            402 => Self::Quota,
            403 => Self::Permission,
            404 => Self::NotFound,
            400 | 422 => Self::InvalidRequest,
            429 => Self::RateLimit,
            529 => Self::Overloaded,
            500..=599 => Self::Server,
            _ => Self::Unknown,
        }
    }

    pub(crate) const fn status_hint(self) -> Option<u16> {
        match self {
            Self::Authentication => Some(401),
            Self::Permission => Some(403),
            Self::NotFound => Some(404),
            Self::InvalidRequest => Some(400),
            Self::RateLimit => Some(429),
            Self::Quota => Some(402),
            Self::Overloaded => Some(529),
            Self::Server => Some(503),
            Self::Unknown => None,
        }
    }
}

/// Cloneable diagnostic cause retained by a provider failure.
#[derive(Clone)]
pub struct ProviderFailureSource(Arc<dyn StdError + Send + Sync>);

impl ProviderFailureSource {
    pub(crate) fn new(source: impl StdError + Send + Sync + 'static) -> Self {
        Self(Arc::new(source))
    }
}

impl fmt::Debug for ProviderFailureSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ProviderFailureSource")
            .field(&self.0)
            .finish()
    }
}

impl fmt::Display for ProviderFailureSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl StdError for ProviderFailureSource {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        // This wrapper already prints the error it holds.
        self.0.source()
    }
}

/// Failure returned by a provider while preparing or streaming a response.
#[derive(Debug, Error, Clone)]
#[non_exhaustive]
pub enum ProviderFailure {
    #[error("provider HTTP error ({status}): {message}")]
    Http {
        status: u16,
        message: String,
        code: ProviderErrorCode,
        provider_type: Option<String>,
        provider_code: Option<String>,
        retry_after_secs: Option<u64>,
        #[source]
        source: Option<ProviderFailureSource>,
    },
    #[error("provider transport error: {message}")]
    Transport {
        message: String,
        #[source]
        source: Option<ProviderFailureSource>,
    },
    #[error("provider response decode error: {message}")]
    Decode {
        message: String,
        #[source]
        source: Option<ProviderFailureSource>,
    },
    #[error("provider configuration error: {message}")]
    Configuration { message: String },
}

/// Provider-enforced account limit represented by an HTTP failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderLimitKind {
    RateLimit,
    Quota,
}

/// Result type for provider response streaming.
pub type ProviderResult<T> = std::result::Result<T, ProviderFailure>;

/// Preserves the underlying provider error while distinguishing an already
/// accepted turn from a prompt rejected at admission.
#[derive(Debug, Error)]
#[error("The provider failed after a tool result was recorded")]
pub(crate) struct AfterToolResult;

/// Format a terminal provider failure with the same recovery guidance on every
/// product surface.
pub(crate) fn agent_failure_detail(error: &anyhow::Error) -> String {
    let mut detail = format!("{error:#}");
    if let Some(hint) = error
        .downcast_ref::<ProviderFailure>()
        .filter(|failure| {
            !error.is::<AfterToolResult>()
                || !matches!(
                    failure,
                    ProviderFailure::Http {
                        status: 400 | 422,
                        ..
                    }
                )
        })
        .and_then(ProviderFailure::user_action_hint)
    {
        detail.push_str("\n\nAction: ");
        detail.push_str(hint);
    }
    detail
}

impl ProviderFailure {
    /// The provider explicitly refused this input. Timeouts, lost connections
    /// and rate limits retain their separate retry and recovery policy.
    pub(crate) fn rejected_input(&self) -> bool {
        matches!(
            self,
            Self::Http {
                status: 400 | 401 | 403 | 413 | 422,
                ..
            }
        )
    }

    pub fn is_retryable(&self) -> bool {
        if self.limit_kind() == Some(ProviderLimitKind::Quota) {
            return false;
        }
        // 529 is Anthropic's overload status (also emitted as an
        // `overloaded_error` frame mid-stream); treat it like the other
        // transient classes.
        matches!(
            self,
            Self::Http {
                code: ProviderErrorCode::RateLimit
                    | ProviderErrorCode::Overloaded
                    | ProviderErrorCode::Server,
                ..
            } | Self::Http {
                status: 429 | 500 | 502 | 503 | 504 | 529,
                ..
            } | Self::Transport { .. }
                | Self::Decode { .. }
        )
    }

    /// Classify provider-enforced rate and account limits without exposing the
    /// provider's response body to terminal-state persistence.
    pub(crate) fn limit_kind(&self) -> Option<ProviderLimitKind> {
        let Self::Http {
            status,
            message,
            code,
            ..
        } = self
        else {
            return None;
        };
        match code {
            ProviderErrorCode::Quota => Some(ProviderLimitKind::Quota),
            _ if *status == 402 || message_signals_quota_exhaustion(message) => {
                Some(ProviderLimitKind::Quota)
            }
            ProviderErrorCode::RateLimit => Some(ProviderLimitKind::RateLimit),
            _ if *status == 429 => Some(ProviderLimitKind::RateLimit),
            _ => None,
        }
    }

    /// Build a typed error from an in-stream error frame, mapping the provider's
    /// error `type`/`code` onto an HTTP-status proxy so transient overload and
    /// rate-limit frames are retried by `chat_stream_with_retry` exactly like an
    /// up-front non-2xx response. Both `type` and `code` are consulted (OpenAI
    /// often keys the generic class in `type` and the specific one in `code`),
    /// and the first recognized class wins. Unknown/permanent classes map to 400
    /// so they surface immediately instead of being retried.
    pub fn from_stream_error(
        error_type: Option<&str>,
        error_code: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        let code = ProviderErrorCode::from_provider_fields(error_type, error_code);
        let status = code.status_hint().unwrap_or(400);
        Self::http_with_details(
            status,
            message,
            code,
            error_type.map(str::to_owned),
            error_code.map(str::to_owned),
            None,
            None,
        )
    }

    /// A retryable error for a corrupt or truncated stream frame (malformed JSON,
    /// or a frame the server cut off mid-flight).
    pub fn stream_decode(message: impl Into<String>) -> Self {
        Self::Decode {
            message: message.into(),
            source: None,
        }
    }

    pub(crate) fn stream_decode_with_source(
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self::Decode {
            message: message.into(),
            source: Some(ProviderFailureSource::new(source)),
        }
    }

    /// A retryable error for a transport-level stream failure: the connection was
    /// reset, the response body read errored, or a chunk timed out mid-stream
    /// (e.g. an HTTP/2 stream reset). These are transient and safe to retry — a
    /// stream that dies mid-flight returns `Err` before any tool call is
    /// dispatched, so the turn had no side effects. The retry coordinator
    /// handles this variant exhaustively rather than recovering it by downcast.
    pub fn transport(message: impl Into<String>) -> Self {
        Self::Transport {
            message: message.into(),
            source: None,
        }
    }

    pub(crate) fn transport_with_source(
        message: impl Into<String>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Self {
        Self::Transport {
            message: message.into(),
            source: Some(ProviderFailureSource::new(source)),
        }
    }

    /// Build an HTTP failure when only status, message, and retry timing are known.
    pub fn http(status: u16, message: impl Into<String>, retry_after_secs: Option<u64>) -> Self {
        Self::http_with_details(
            status,
            message,
            ProviderErrorCode::from_status(status),
            None,
            None,
            retry_after_secs,
            None,
        )
    }

    pub(crate) fn http_with_details(
        status: u16,
        message: impl Into<String>,
        code: ProviderErrorCode,
        provider_type: Option<String>,
        provider_code: Option<String>,
        retry_after_secs: Option<u64>,
        source: Option<ProviderFailureSource>,
    ) -> Self {
        Self::Http {
            status,
            message: message.into(),
            code,
            provider_type,
            provider_code,
            retry_after_secs,
            source,
        }
    }

    /// A non-retryable error caused by invalid provider configuration or request
    /// construction.
    pub fn configuration(message: impl Into<String>) -> Self {
        Self::Configuration {
            message: message.into(),
        }
    }

    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Http {
                retry_after_secs, ..
            } => *retry_after_secs,
            Self::Transport { .. } | Self::Decode { .. } | Self::Configuration { .. } => None,
        }
    }

    /// Actionable guidance after a provider failure becomes terminal. Transient
    /// failures are still retried first by the agent's bounded retry policy.
    pub(crate) fn user_action_hint(&self) -> Option<&'static str> {
        match self {
            Self::Http {
                code: ProviderErrorCode::Authentication,
                ..
            }
            | Self::Http { status: 401, .. } => Some(
                "The provider rejected the active credential. Run /authorize to replace it; for Codex, run `codex login` first.",
            ),
            Self::Http {
                code: ProviderErrorCode::Permission,
                ..
            }
            | Self::Http { status: 403, .. } => Some(
                "The account cannot access this request or model. Check account permissions, or choose another model with /model.",
            ),
            Self::Http {
                code: ProviderErrorCode::NotFound,
                ..
            }
            | Self::Http { status: 404, .. } => Some(
                "The selected model or provider endpoint is no longer available. Choose an available target with /model or /provider, then retry.",
            ),
            Self::Http { status: 413, .. } => Some(
                "The request is too large. Shorten the prompt or attachments, or compact the conversation before retrying.",
            ),
            Self::Http {
                status: 400 | 422, ..
            } => Some(
                "The provider rejected the request. Edit the prompt or choose another model with /model before trying again.",
            ),
            Self::Transport { .. } => Some(
                "The provider could not be reached after bounded retries. Check the network, provider status, and configured endpoint, then resume the session.",
            ),
            Self::Http { .. } | Self::Decode { .. } | Self::Configuration { .. } => None,
        }
    }
}

fn message_signals_quota_exhaustion(message: &str) -> bool {
    let normalized = message.to_ascii_lowercase();
    [
        "insufficient_quota",
        "insufficient quota",
        "credit balance is too low",
        "credits exhausted",
        "out of credits",
        "billing hard limit",
        "spend limit",
        "payment required",
    ]
    .iter()
    .any(|marker| normalized.contains(marker))
}

#[cfg(test)]
mod provider_failure_tests {
    use super::{ProviderErrorCode, ProviderFailure, ProviderLimitKind};

    fn status(error: &ProviderFailure) -> u16 {
        let ProviderFailure::Http { status, .. } = error else {
            panic!("expected HTTP failure")
        };
        *status
    }

    #[test]
    fn permanent_provider_failures_include_actionable_hints() {
        let unauthorized = ProviderFailure::http(401, "expired", None);
        let forbidden = ProviderFailure::http(403, "denied", None);
        let invalid = ProviderFailure::http(400, "unsupported parameter", None);
        let detail = super::agent_failure_detail(&anyhow::Error::new(invalid));
        assert!(detail.contains("unsupported parameter") && detail.contains("/model"));
        let unavailable = ProviderFailure::http(503, "down", None);
        let removed_target = ProviderFailure::http(404, "model not found", None);
        let offline = ProviderFailure::transport("offline");

        assert!(
            unauthorized
                .user_action_hint()
                .unwrap()
                .contains("/authorize")
        );
        assert!(forbidden.user_action_hint().unwrap().contains("/model"));
        let target_hint = removed_target.user_action_hint().unwrap();
        assert!(target_hint.contains("/model"));
        assert!(target_hint.contains("/provider"));
        assert!(offline.user_action_hint().unwrap().contains("resume"));
        assert!(unavailable.user_action_hint().is_none());
    }

    #[test]
    fn from_stream_error_maps_transient_classes_to_retryable_statuses() {
        let overloaded = ProviderFailure::from_stream_error(Some("overloaded_error"), None, "x");
        assert_eq!(status(&overloaded), 529);
        assert!(overloaded.is_retryable());

        let rate_limited = ProviderFailure::from_stream_error(Some("rate_limit_error"), None, "x");
        assert_eq!(status(&rate_limited), 429);
        assert!(rate_limited.is_retryable());

        let server = ProviderFailure::from_stream_error(Some("api_error"), None, "x");
        assert_eq!(status(&server), 503);
        assert!(server.is_retryable());

        // A generic `type` with the specific class in `code` is still mapped —
        // OpenAI keys rate limits this way.
        let by_code =
            ProviderFailure::from_stream_error(Some("requests"), Some("rate_limit_exceeded"), "x");
        assert_eq!(status(&by_code), 429);
        assert!(by_code.is_retryable());
        let ProviderFailure::Http {
            code,
            provider_type,
            provider_code,
            ..
        } = by_code
        else {
            panic!("expected HTTP failure")
        };
        assert_eq!(code, ProviderErrorCode::RateLimit);
        assert_eq!(provider_type.as_deref(), Some("requests"));
        assert_eq!(provider_code.as_deref(), Some("rate_limit_exceeded"));
    }

    #[test]
    fn provider_limits_distinguish_transient_rate_limits_from_quota_walls() {
        let rate_limit = ProviderFailure::http(429, "requests per minute exceeded", Some(10));
        assert_eq!(rate_limit.limit_kind(), Some(ProviderLimitKind::RateLimit));
        assert!(rate_limit.is_retryable());

        for quota in [
            ProviderFailure::http(429, "code=insufficient_quota", None),
            ProviderFailure::http(402, "payment required", None),
        ] {
            assert_eq!(quota.limit_kind(), Some(ProviderLimitKind::Quota));
            assert!(!quota.is_retryable());
        }
    }

    #[test]
    fn from_stream_error_treats_unknown_and_permanent_classes_as_non_retryable() {
        let unknown = ProviderFailure::from_stream_error(None, None, "x");
        assert!(!unknown.is_retryable());

        let permanent =
            ProviderFailure::from_stream_error(Some("invalid_request_error"), None, "x");
        assert!(!permanent.is_retryable());
    }

    #[test]
    fn http_529_is_retryable() {
        let overloaded = ProviderFailure::http(529, "overloaded", None);
        assert!(overloaded.is_retryable());
    }

    #[test]
    fn structured_codes_take_precedence_over_http_status() {
        let quota = ProviderFailure::http_with_details(
            429,
            "requests blocked",
            ProviderErrorCode::Quota,
            None,
            Some("insufficient_quota".to_string()),
            None,
            None,
        );
        assert_eq!(quota.limit_kind(), Some(ProviderLimitKind::Quota));
        assert!(!quota.is_retryable());
    }

    #[test]
    fn transport_and_decode_are_retryable_but_configuration_is_not() {
        let transport = ProviderFailure::transport("Stream read error: connection reset");
        assert!(transport.is_retryable());
        assert!(ProviderFailure::stream_decode("truncated JSON").is_retryable());
        assert!(!ProviderFailure::configuration("missing API key").is_retryable());
    }
}

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Provider-reported prompt-cache counters for input tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct InputCacheUsage {
    pub read_tokens: u64,
    pub creation_tokens: u64,
    pub total_input_tokens: u64,
}

impl InputCacheUsage {
    pub const fn new(read_tokens: u64, creation_tokens: u64, total_input_tokens: u64) -> Self {
        Self {
            read_tokens,
            creation_tokens,
            total_input_tokens,
        }
    }

    pub fn hit_rate_percent(self) -> Option<u64> {
        self.read_tokens
            .saturating_mul(1000)
            .checked_div(self.total_input_tokens)
    }
}

/// Ground-truth token counts reported by the provider for a single turn.
/// `None` on a `StreamedResponse` means the provider did not report usage.
///
/// # `prompt_tokens` convention
///
/// [`prompt_tokens`](Self::prompt_tokens) is the **full input count including
/// cached tokens**, uniform across every provider, so
/// `input_cache.total_input_tokens == prompt_tokens` whenever cache counters
/// were reported. Providers that report cache separately on the wire (Anthropic
/// reports a non-cached `input_tokens` plus cache read/creation) are normalized
/// to this convention in `usage.rs` before constructing `TokenUsage`.
///
/// The per-class split for cost lives in [`input_cache`](Self::input_cache);
/// `ModelPricing::cost_micros_for_usage` derives fresh input as
/// `prompt_tokens - cache_read - cache_creation` and prices each class at its
/// own rate. Context-pressure / compaction consumers can use `prompt_tokens`
/// (or the equivalent `input_cache.total_input_tokens`) directly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub input_cache: Option<InputCacheUsage>,
}

pub(crate) fn token_count_u32(value: Option<u64>) -> u32 {
    let Some(value) = value else {
        return 0;
    };
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Reuse an HTTP connection pool within a Tokio runtime when possible. A pooled connection
/// is driven by the runtime that opened it, so reusing it from another runtime
/// can lose in-flight requests when the original runtime shuts down.
pub(crate) fn http_client() -> reqwest::Client {
    static CLIENT: std::sync::Mutex<Option<(tokio::runtime::Id, reqwest::Client)>> =
        std::sync::Mutex::new(None);
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return new_client();
    };
    let mut cached = CLIENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((id, client)) = cached.as_ref()
        && *id == handle.id()
    {
        return client.clone();
    }
    let client = new_client();
    *cached = Some((handle.id(), client.clone()));
    client
}

fn new_client() -> reqwest::Client {
    // The bundled certificates always load, so the default is never reached.
    crate::util::http::build_client(reqwest::Client::builder).unwrap_or_default()
}

#[cfg(test)]
mod http_client_tests {
    #[test]
    fn shared_client_does_not_depend_on_another_live_runtime() {
        use std::io::{Read, Write};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (request_tx, request_rx) = std::sync::mpsc::channel();
        let running = Arc::new(AtomicBool::new(true));
        let released = Arc::new(AtomicBool::new(false));
        let count = Arc::new(AtomicUsize::new(0));
        let server_running = running.clone();
        let server_released = released.clone();
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while server_running.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let running = server_running.clone();
                        let released = server_released.clone();
                        let count = count.clone();
                        let request_tx = request_tx.clone();
                        handlers.push(std::thread::spawn(move || {
                            stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
                            let mut buf = [0; 4096];
                            let mut request = Vec::new();
                            while running.load(Ordering::Acquire) {
                                match stream.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(len) => {
                                        request.extend_from_slice(&buf[..len]);
                                        if !request.windows(4).any(|part| part == b"\r\n\r\n") { continue; }
                                        request.clear();
                                        if count.fetch_add(1, Ordering::AcqRel) == 1 {
                                            let _ = request_tx.send(());
                                            while !released.load(Ordering::Acquire) && running.load(Ordering::Acquire) { std::thread::sleep(Duration::from_millis(5)); }
                                        }
                                        if stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok").is_err() { break; }
                                    }
                                    Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {},
                                    Err(_) => break,
                                }
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("server accept failed: {error}"),
                }
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });
        let first_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let url = format!("http://{address}/models");
        first_runtime.block_on(async {
            super::http_client()
                .get(&url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        });
        let second = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                super::http_client()
                    .get(&url)
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await
            })
        });
        let received = request_rx.recv_timeout(Duration::from_secs(4)).is_ok();
        drop(first_runtime);
        released.store(true, Ordering::Release);
        let result = second.join().unwrap();
        running.store(false, Ordering::Release);
        server.join().unwrap();
        assert!(received, "the second request did not reach the server");
        assert!(
            result.is_ok(),
            "request failed after the other runtime exited: {result:?}"
        );
    }

    #[test]
    fn shared_client_survives_sequential_tokio_runtimes() {
        use std::io::{Read, Write};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        use std::time::Duration;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let server_running = running.clone();
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while server_running.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let running = server_running.clone();
                        handlers.push(std::thread::spawn(move || {
                            stream.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
                            let mut bytes = [0; 4096];
                            let mut request = Vec::new();
                            while running.load(Ordering::Acquire) {
                                match stream.read(&mut bytes) {
                                    Ok(0) => break,
                                    Ok(len) => {
                                        request.extend_from_slice(&bytes[..len]);
                                        if !request.windows(4).any(|part| part == b"\r\n\r\n") { continue; }
                                        request.clear();
                                        if stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok").is_err() { break; }
                                    },
                                    Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {},
                                    Err(_) => break,
                                }
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("server accept failed: {error}"),
                }
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });
        let send = || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                super::http_client()
                    .get(format!("http://{address}/models"))
                    .timeout(Duration::from_secs(3))
                    .send()
                    .await?
                    .text()
                    .await
            })
        };
        let first = send();
        let second = send();
        running.store(false, Ordering::Release);
        server.join().unwrap();
        assert_eq!(first.unwrap(), "ok");
        assert_eq!(second.unwrap(), "ok");
    }
}

/// Mint a conversation-stable UUIDv7 cache-routing key for OpenAI-family
/// transports (`prompt_cache_key` on Chat Completions / Responses).
///
/// IMPORTANT CODEX ROUTING CONTRACT: the official Codex client uses UUIDv7 for
/// its thread and session identity. Live testing with a custom `bonsai-*`
/// header value left reuse pinned to the initial 14,080-token prefix; a valid
/// UUID let the next turns grow to 98.7%. Keep this standards-compliant format.
/// UUID is also a valid opaque `prompt_cache_key` for other OpenAI-compatible
/// providers, so this does not change their cache policy or request layout.
pub(crate) fn new_conversation_cache_key() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// Return a valid, stable Codex thread/session ID for a persisted cache key.
///
/// New sessions already store UUIDv7. Sessions created by older Bonsai builds
/// keep their original `prompt_cache_key` so an existing warm route is not
/// discarded; only the Codex routing headers receive a deterministic UUID.
/// This compatibility mapping must remain stable across process resumes.
pub(crate) fn codex_routing_thread_id(conversation_key: &str) -> String {
    if let Ok(id) = uuid::Uuid::parse_str(conversation_key) {
        return id.to_string();
    }

    let digest = blake3::hash(conversation_key.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    // RFC 9562 name-based UUID shape. The digest supplies identity; setting
    // version/variant bits makes legacy keys acceptable anywhere that parses
    // Codex's thread headers as UUIDs.
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Scope a conversation cache key to one prompt lane.
///
/// One conversation multiplexes several system prompts over a single provider
/// instance: plan mode and coding mode swap personas in place, and subagent
/// traffic can ride the parent provider. OpenAI's automatic prompt caching
/// routes by `prompt_cache_key` plus the prompt head, so lanes sharing one key
/// while sending different prefixes collide on one cache route — forensics
/// measured the planning lane at 0% cache hits over five turns while
/// the coding lane ran at 50%. Suffixing the key with a fingerprint of the
/// lane's byte-stable persona gives each lane its own stable route while letting
/// parent/subagent lanes with the same persona share a warm route even when
/// their project-context tails advertise different tool scopes.
pub(crate) fn lane_scoped_cache_key(conversation_key: &str, lane_instructions: &str) -> String {
    if lane_instructions.is_empty() {
        return conversation_key.to_string();
    }
    let stable_persona = lane_instructions
        .split_once("\n\n# Project context")
        .map_or(lane_instructions, |(persona, _)| persona);
    let lane = blake3::hash(stable_persona.as_bytes()).to_hex();
    format!("{conversation_key}-{}", &lane[..8])
}

#[cfg(test)]
mod cache_key_tests {
    use super::{codex_routing_thread_id, lane_scoped_cache_key, new_conversation_cache_key};

    #[test]
    fn new_cache_keys_are_uuid_v7() {
        let first = uuid::Uuid::parse_str(&new_conversation_cache_key()).unwrap();
        let second = uuid::Uuid::parse_str(&new_conversation_cache_key()).unwrap();

        assert_eq!(first.get_version_num(), 7);
        assert_eq!(second.get_version_num(), 7);
        assert_ne!(first, second);
    }

    #[test]
    fn legacy_cache_keys_map_to_stable_valid_codex_thread_ids() {
        let legacy = "bonsai-18c1f4470ea6a260-0";
        let first = codex_routing_thread_id(legacy);

        assert_eq!(first, codex_routing_thread_id(legacy));
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        assert_ne!(first, codex_routing_thread_id("bonsai-another-session"));
    }

    #[test]
    fn uuid_cache_keys_are_used_directly_as_codex_thread_ids() {
        let key = "01990abc-1234-7def-8123-456789abcdef";
        assert_eq!(codex_routing_thread_id(key), key);
    }

    #[test]
    fn lane_scoped_cache_key_is_stable_per_lane_and_distinct_across_lanes() {
        let planning = lane_scoped_cache_key("bonsai-abc", "planning persona");
        let coding = lane_scoped_cache_key("bonsai-abc", "coding persona");
        assert_eq!(
            planning,
            lane_scoped_cache_key("bonsai-abc", "planning persona"),
            "same lane must map to the same key across turns",
        );
        assert_ne!(
            planning, coding,
            "different lanes must not share a cache route",
        );
        assert!(planning.starts_with("bonsai-abc-"));
    }

    #[test]
    fn lane_scoped_cache_key_without_instructions_falls_back_to_conversation_key() {
        assert_eq!(lane_scoped_cache_key("bonsai-abc", ""), "bonsai-abc");
    }

    #[test]
    fn lane_cache_route_ignores_project_context_tail() {
        let parent = lane_scoped_cache_key(
            "bonsai-abc",
            "coding persona\n\n# Project context\nparent tools",
        );
        let subagent = lane_scoped_cache_key(
            "bonsai-abc",
            "coding persona\n\n# Project context\nread-only tools",
        );

        assert_eq!(parent, subagent);
    }
}

/// Why a provider ended a streamed generation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    GenerationBudget,
    ContentFilter,
    Other(String),
}

/// Typed terminal state for one provider stream.
///
/// A transport must only construct [`Completed`](Self::Completed) or
/// [`Incomplete`](Self::Incomplete) after observing its protocol's terminal
/// signal. Cancellation is represented separately so callers cannot mistake a
/// partial response for a completed turn.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamTerminal {
    Completed(FinishReason),
    Incomplete(FinishReason),
    Interrupted,
}

impl StreamTerminal {
    pub(crate) fn from_finish_reason(reason: FinishReason) -> Self {
        if matches!(
            reason,
            FinishReason::Length | FinishReason::GenerationBudget
        ) {
            Self::Incomplete(reason)
        } else {
            Self::Completed(reason)
        }
    }

    pub(crate) const fn finish_reason(&self) -> Option<&FinishReason> {
        match self {
            Self::Completed(reason) | Self::Incomplete(reason) => Some(reason),
            Self::Interrupted => None,
        }
    }

    pub(crate) const fn is_interrupted(&self) -> bool {
        matches!(self, Self::Interrupted)
    }
}

impl Default for StreamTerminal {
    fn default() -> Self {
        Self::Completed(FinishReason::Stop)
    }
}

impl FinishReason {
    pub(crate) fn from_openai(value: &str) -> Self {
        match value {
            "stop" | "end_turn" | "stop_sequence" => Self::Stop,
            "tool_calls" | "tool_use" => Self::ToolCalls,
            "length" | "max_tokens" | "max_output_tokens" | "model_context_window_exceeded" => {
                Self::Length
            }
            "generation_budget" => Self::GenerationBudget,
            "content_filter" | "refusal" => Self::ContentFilter,
            other => Self::Other(other.to_string()),
        }
    }

    pub(crate) fn as_db_str(&self) -> &str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
            Self::Length => "length",
            Self::GenerationBudget => "generation_budget",
            Self::ContentFilter => "content_filter",
            Self::Other(value) => value,
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Self {
        Self::from_openai(value)
    }
}

/// Per-call overrides that do not mutate the conversation's saved model state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderRequestOptions {
    pub reasoning: Option<ReasoningSelection>,
}

impl ProviderRequestOptions {
    pub const fn with_reasoning(reasoning: ReasoningSelection) -> Self {
        Self {
            reasoning: Some(reasoning),
        }
    }
}

#[derive(Debug, Default)]
pub struct StreamedResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub terminal: StreamTerminal,
    /// Real token usage from the provider, when reported.
    pub usage: Option<TokenUsage>,
    /// Unicode scalar count streamed through the reasoning channel.
    pub reasoning_chars: usize,
}

impl StreamedResponse {
    /// An empty response marking a turn cancelled before any output arrived.
    pub fn interrupted() -> Self {
        Self {
            terminal: StreamTerminal::Interrupted,
            ..Self::default()
        }
    }

    pub(crate) const fn is_interrupted(&self) -> bool {
        self.terminal.is_interrupted()
    }

    pub(crate) const fn finish_reason(&self) -> Option<&FinishReason> {
        self.terminal.finish_reason()
    }
}

/// Build and serialize a provider request body, shared across all wire
/// transports so their stream loops focus on protocol differences.
///
/// Every `chat_stream_with_options` opens with this identical prologue:
/// authorize → build the request body → capture a wire preview → serialize
/// to JSON. The three steps are provider-specific methods; the error mapping
/// and diagnostics capture are identical.
pub(crate) fn serialize_request_body(
    provider_label: &str,
    authorize: impl FnOnce() -> Result<()>,
    build_body: impl FnOnce() -> Result<serde_json::Value>,
    preview_from: impl FnOnce(serde_json::Value) -> ProviderRequestPreview,
    diagnostics_slot: &std::sync::Mutex<Option<ProviderRequestDiagnostics>>,
) -> ProviderResult<Vec<u8>> {
    authorize().map_err(|error| ProviderFailure::configuration(error.to_string()))?;
    let body = build_body().map_err(|error| ProviderFailure::configuration(error.to_string()))?;
    let preview = preview_from(body);
    ProviderRequestDiagnostics::capture(preview, diagnostics_slot).map_err(|error| {
        ProviderFailure::configuration(format!(
            "Failed to serialize {provider_label} request body: {error}"
        ))
    })
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// Credential-free preparation metadata for opt-in portable eval streams.
    fn eval_stream_preparation(&self) -> anyhow::Result<Option<opencode::PortableChatPreparation>> {
        Ok(None)
    }
    /// Build protocol data without authorization, IO, diagnostic capture, or
    /// mutation. Counting and transmission share this pure boundary.
    ///
    /// # Errors
    /// Returns provenance-alignment and request-construction failures.
    fn prepare_request_for_estimation(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: ProviderRequestOptions,
        context: &ProviderRequestContext,
    ) -> ProviderResult<PreparedProviderRequest> {
        context.validate_assistant_count(
            messages
                .iter()
                .filter(|message| matches!(message, ChatCompletionRequestMessage::Assistant(_)))
                .count(),
        )?;
        let reasoning = self.reasoning_for_request(messages, options, context)?;
        let messages = serde_json::to_value(messages).map_err(|error| {
            ProviderFailure::configuration(format!("Failed to prepare messages: {error}"))
        })?;
        let tools = serde_json::to_value(tools).map_err(|error| {
            ProviderFailure::configuration(format!("Failed to prepare tools: {error}"))
        })?;
        Ok(PreparedProviderRequest {
            protocol: None,
            body: serde_json::json!({"messages":messages,"tools":tools}),
            reasoning,
            native_budget: Vec::new(),
            count_endpoint: None,
            count_auth_header: None,
        })
    }
    /// True only when the current transport explicitly limits a response to
    /// one tool call. Unknown capabilities keep the ordinary tool inventory.
    fn requires_single_tool_call(&self) -> bool {
        false
    }

    /// Select the provider's project-state cache representation.
    ///
    /// IMPORTANT CACHE COMPATIBILITY CONTRACT: the default deliberately keeps
    /// the historic Chat Completions/Anthropic behavior. Do not change the
    /// default globally. Only providers whose live backend requires exact
    /// append-only history (currently Codex Responses and OpenCode's declared
    /// rolling-history layout) should override it.
    fn project_state_cache_strategy(&self) -> ProjectStateCacheStrategy {
        ProjectStateCacheStrategy::MutableSystemTail
    }

    /// Replace the cache-routing identity for this conversation.
    ///
    /// OpenAI-family providers override this so a persisted Bonsai session can
    /// keep the same warm cache route after resume or a provider rebuild. Other
    /// transports intentionally ignore it.
    fn set_conversation_cache_key(&mut self, _key: &str) {}

    /// Attach the durable session's tool identities before provider invocation.
    /// Implementations allocate canonical IDs before recording replay state.
    fn set_tool_call_identity_store(&mut self, _store: ToolCallIdentityStore) {}

    /// Attach native protocol data owned by the durable conversation.
    fn set_native_replay_store(&mut self, _store: NativeReplayStore) {}

    /// Reasoning selection baked into this provider's current run target.
    fn reasoning(&self) -> ReasoningSelection {
        ReasoningSelection::Default
    }

    /// One stronger request-local effort advertised by the active model.
    /// Returns `None` when the provider cannot prove a portable escalation.
    fn reasoning_escalation(&self) -> Option<ReasoningSelection> {
        None
    }

    #[cfg(test)]
    fn preview_request(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
    ) -> Result<ProviderRequestPreview> {
        let body = json!({
            "messages": messages,
            "tools": tools,
        });
        Ok(ProviderRequestPreview::with_wire_sections(
            "POST",
            "provider request",
            body.clone(),
            wire_sections_from_body(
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
                false,
            ),
        ))
    }

    #[cfg(test)]
    fn preview_request_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        _context: &ProviderRequestContext,
    ) -> Result<ProviderRequestPreview> {
        self.preview_request(messages, tools)
    }

    /// Remove diagnostics captured from the most recent JSON request body.
    /// Providers that do not own a JSON transport may leave this unsupported.
    fn take_last_request_diagnostics(&self) -> Option<ProviderRequestDiagnostics> {
        None
    }

    /// Resolve effective effort without issuing a request or changing state.
    /// A transport may pin settings while continuing a native tool turn.
    ///
    /// # Errors
    /// Returns a failure if request provenance cannot be safely aligned.
    fn reasoning_for_request(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        options: ProviderRequestOptions,
        _context: &ProviderRequestContext,
    ) -> ProviderResult<ReasoningSelection> {
        Ok(options.reasoning.unwrap_or_else(|| self.reasoning()))
    }

    /// Stream using the conversation defaults and no replay provenance.
    async fn chat_stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        cancellation_token: tokio_util::sync::CancellationToken,
        sink: SharedSink,
    ) -> ProviderResult<StreamedResponse> {
        self.chat_stream_with_options(
            messages,
            tools,
            ProviderRequestOptions::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    /// Stream with request-local overrides and no replay provenance.
    async fn chat_stream_with_options(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: ProviderRequestOptions,
        cancellation_token: tokio_util::sync::CancellationToken,
        sink: SharedSink,
    ) -> ProviderResult<StreamedResponse> {
        self.chat_stream_with_context(
            messages,
            tools,
            options,
            &ProviderRequestContext::default(),
            cancellation_token,
            sink,
        )
        .await
    }

    /// Perform one attempt, preserving immutable response provenance outside
    /// the wire messages. Wrappers count or record the attempt only here.
    async fn chat_stream_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        options: ProviderRequestOptions,
        context: &ProviderRequestContext,
        cancellation_token: tokio_util::sync::CancellationToken,
        sink: SharedSink,
    ) -> ProviderResult<StreamedResponse>;
}

/// Construct the concrete [`Provider`] for a resolved run target. This is the
/// single place the transport↔implementation mapping lives, so adding a
/// provider on an existing transport needs no new provider type.
pub(crate) fn provider_for(
    metadata: &ProviderMetadata,
    session: &ProviderSession,
    target: &RunTarget,
) -> Box<dyn Provider> {
    match target.transport {
        TransportProtocol::OpenAiChat => Box::new(
            opencode::OpenAiCompatibleProvider::with_api_key_policy(
                metadata.id.as_ref(),
                session,
                target,
                match metadata.auth_requirement {
                    AuthRequirement::ApiKeyOptional => opencode::ApiKeyPolicy::Optional,
                    AuthRequirement::ApiKeyRequired
                    | AuthRequirement::EndpointApiKey
                    | AuthRequirement::CodexCache => opencode::ApiKeyPolicy::Required,
                },
                metadata.capabilities,
            )
            .with_auth_header(metadata.auth_header.clone()),
        ),
        TransportProtocol::AnthropicMessages => {
            Box::new(anthropic::AnthropicCompatibleProvider::new(
                metadata.id.as_ref(),
                session,
                target,
                anthropic::AnthropicTransportFlags {
                    require_api_key: metadata.auth_requirement != AuthRequirement::ApiKeyOptional,
                    supports_prompt_cache: metadata.capabilities.supports_prompt_cache,
                    // The target carries the per-model catalog feature; the
                    // metadata flag keeps known-vision providers (native
                    // Anthropic) working when the catalog has no row.
                    supports_vision: target.supports_vision
                        || metadata.capabilities.supports_vision,
                },
                metadata.raw_api_key_header_name(),
            ))
        }
        TransportProtocol::CodexResponses => Box::new(codex::CodexProvider::new(session, target)),
    }
}

pub(crate) fn fallback_run_target(
    metadata: &ProviderMetadata,
    session: &ProviderSession,
) -> RunTarget {
    let connection_id = crate::model_catalog::ConnectionId::fallback(&metadata.id);
    let remote_model_id: Box<str> = if session.model.trim().is_empty() {
        metadata.default_model.as_ref().into()
    } else {
        session.model.trim().into()
    };
    let model_id = remote_model_id
        .as_ref()
        .parse()
        .unwrap_or_else(|_err| crate::model_catalog::ModelId::fallback(&connection_id));
    let base_url = if session.base_url.trim().is_empty() {
        metadata.default_base_url.as_ref().into()
    } else {
        session.base_url.trim().trim_end_matches('/').into()
    };
    let transport = TransportProtocol::from(metadata.protocol);
    let reasoning = session
        .model_reasoning
        .get(session.model.as_str())
        .copied()
        .unwrap_or(session.reasoning);
    let reasoning = if metadata.capabilities.supports_reasoning(reasoning) {
        reasoning
    } else {
        crate::provider::ReasoningSelection::default()
    };
    let reasoning_escalation = reasoning.next_higher_supported(metadata.capabilities.reasoning);
    RunTarget {
        connection_id,
        model_id,
        remote_model_id,
        base_url,
        transport,
        prompt_cache_header: None,
        prompt_cache_policy: crate::model_catalog::PromptCachePolicy::TransportDefault,
        reasoning_codec: crate::provider::ReasoningCodec::default_for_transport(transport),
        endpoint_path: (!metadata.endpoint_path.is_empty())
            .then(|| metadata.endpoint_path.as_ref().into()),
        context_window: session.context_window.or(metadata.context_window),
        output_limit: None,
        reasoning,
        reasoning_escalation,
        supports_vision: metadata.capabilities.supports_vision,
        use_responses_lite: false,
    }
}

#[async_trait]
pub trait ProviderFactory: Send + Sync {
    fn metadata(&self) -> &ProviderMetadata;

    fn build_target(&self, session: &ProviderSession, target: &RunTarget) -> Box<dyn Provider> {
        provider_for(self.metadata(), session, target)
    }

    async fn authorize(&self, input: AuthInput) -> Result<AuthorizeOutcome> {
        match self.metadata().auth_requirement {
            AuthRequirement::ApiKeyRequired => auth::authorize_api_key(self.metadata(), input),
            AuthRequirement::ApiKeyOptional | AuthRequirement::EndpointApiKey => {
                anyhow::bail!(
                    "{} requires endpoint authorization setup",
                    self.metadata().display_name
                )
            }
            AuthRequirement::CodexCache => {
                anyhow::bail!(
                    "{} requires Codex cache authorization",
                    self.metadata().display_name
                )
            }
        }
    }

    fn is_authorized(&self, session: &ProviderSession) -> bool {
        auth::is_authorized(self.metadata(), session)
    }

    fn clear_authorization(&self, session: &mut ProviderSession) {
        auth::clear_api_key(session);
    }

    /// Discover model availability, including the provider's offline fallbacks.
    ///
    /// # Errors
    ///
    /// Returns discovery errors according to the provider's fallback policy.
    async fn list_available_models(
        &self,
        session: &ProviderSession,
    ) -> Result<LiveModelAvailability>;

    /// Perform a real, read-only provider request for release diagnostics.
    /// Implementations with offline model-list fallbacks override this so a
    /// fallback cannot be mistaken for network reachability.
    async fn probe_reachability(&self, session: &ProviderSession) -> Result<()> {
        self.list_available_models(session).await.map(|_| ())
    }
}
