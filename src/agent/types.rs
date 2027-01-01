//! Public data types in the agent's API surface: run results, the queued-input
//! channel payloads, and the compaction request/report vocabulary.

use async_openai::types::chat::ChatCompletionRequestMessage;
use tokio_util::sync::CancellationToken;

use crate::model_catalog::ConnectionId;
use crate::protocol::wait::WaitReason;
use crate::provider::{EstimateConfidence, InputCacheUsage, TokenCounterKind};

/// An image attached to a user turn, already encoded and ready to become an
/// image content part. `base64` is the STANDARD-encoded image bytes and `mime`
/// their media type (always `image/png` for clipboard pastes today).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageAttachment {
    pub mime: String,
    pub base64: String,
    /// Encoded (pre-base64) byte length, for size display and token estimation.
    pub byte_len: usize,
}

/// Other people's text that a user attached to a turn, such as an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UntrustedReference {
    /// What it is and where it came from.
    pub(crate) source: String,
    pub(crate) body: String,
}

/// Where the completion contract of a user turn comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum CompletionSource {
    /// Infer it from the text of the turn.
    #[default]
    Prompt,
    /// A trusted structured workflow names its observable effect.
    Workflow(super::TaskCompletionContract),
    /// The turn resumes or retries the latest request, so it is held to that
    /// request rather than to the wording that asked for the resume.
    LatestRequest,
}

/// One user turn's worth of input: the model-facing text plus any attached
/// images. `text` already has paste-chip placeholders expanded (see
/// `Composer::submission`); mention expansion still runs on it downstream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserInput {
    pub text: String,
    pub images: Vec<ImageAttachment>,
    /// Kept out of `text`, which is read as the user's own words.
    pub(crate) references: Vec<UntrustedReference>,
    /// Instructions and a framed selection for the planner, separate from the author's feedback.
    pub(crate) plan_context: Option<Box<str>>,
    pub(crate) external_dirs: Vec<std::path::PathBuf>,
    pub(crate) checkpoint_position: Option<usize>,
    pub(crate) completion: CompletionSource,
    pub(crate) discovery: crate::tool::discovery::DiscoveryMode,
}

impl UserInput {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            external_dirs: crate::mention::external_directory_mentions(&text),
            text,
            ..Self::default()
        }
    }

    pub fn has_images(&self) -> bool {
        !self.images.is_empty()
    }
}

/// A user message queued by the composer while a run is in flight, identified
/// so the UI can later cancel it before it is sent. `display_text` is the
/// compact placeholder shown while queued; `transcript_text` is what the
/// transcript row becomes once sent (paste chips expanded to their content);
/// `input` is the expanded model payload (tagged chip payloads, images
/// attached).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedUserMessage {
    pub id: u64,
    pub display_text: String,
    pub transcript_text: String,
    pub input: UserInput,
}

/// A command on the queued-message channel: enqueue a new message or cancel a
/// previously queued one by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueuedUserMessageCommand {
    Send(QueuedUserMessage),
    Cancel(u64),
}

/// Outcome of an agent run: either the model produced a final answer, or the
/// run was interrupted (cancelled) with whatever partial content was produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentRunResult {
    Completed(String),
    /// The model attempted to finish, but structured task evidence still
    /// showed unresolved work after Bonsai's bounded recovery.
    Incomplete {
        output: String,
        failure: super::CompletionGuardFailure,
    },
    Interrupted(String),
    Waiting(WaitReason),
}

/// Origin and trust class of a message injected into model context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageProvenance {
    Human,
    Goal,
    Harness,
    ProjectState,
    Peer,
    Background,
    Terminal,
    ToolImage,
    Memory,
    /// What a hook of the user asks for.
    Hook,
    UntrustedData,
}

impl MessageProvenance {
    pub(crate) const fn wire_name(self) -> Option<&'static str> {
        match self {
            Self::Human => None,
            Self::Goal => Some("bonsai_goal"),
            Self::Harness => Some("bonsai_harness"),
            Self::ProjectState => Some(crate::context::PROJECT_STATE_MESSAGE_NAME),
            Self::Peer => Some("bonsai_peer"),
            Self::Background => Some("bonsai_background"),
            Self::Terminal => Some("bonsai_terminal"),
            Self::ToolImage => Some("bonsai_tool_image"),
            Self::Memory => Some("bonsai_memory"),
            Self::Hook => Some("bonsai_hook"),
            Self::UntrustedData => Some("bonsai_untrusted"),
        }
    }

    pub(crate) const fn is_trusted_system(self) -> bool {
        matches!(self, Self::Harness)
    }
}

/// Outcome of one network attempt inside a logical provider turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAttemptOutcome {
    Completed,
    Incomplete,
    Interrupted,
    Failed,
}

/// Persisted diagnostics for one provider attempt, including failed retries.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
pub struct ProviderAttemptReport {
    pub(crate) attempt: usize,
    pub(crate) outcome: ProviderAttemptOutcome,
    pub(crate) latency_ms: u64,
    pub(crate) assistant_chars: usize,
    pub(crate) reasoning_chars: usize,
    pub(crate) finish_reason: Option<crate::provider::FinishReason>,
    pub(crate) error_class: Option<String>,
    pub(crate) backoff_ms: Option<u64>,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) cache_read_input_tokens: Option<u64>,
    pub(crate) cache_creation_input_tokens: Option<u64>,
    pub(crate) cache_measured_input_tokens: Option<u64>,
}

/// Persistable snapshot of the model-facing message buffer and its stable row
/// IDs. The IDs are sidecar metadata only; they are never serialized into the
/// provider payload.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ContextMessageSnapshot {
    pub(crate) messages: Vec<ChatCompletionRequestMessage>,
    pub(crate) ids: Vec<String>,
}

/// Messages and their provenance are prepared together so request filtering
/// cannot leave a sidecar aligned with a different copy of the history.
#[derive(Debug, Clone)]
pub(in crate::agent) struct PreparedModelRequest {
    pub(in crate::agent) messages: Vec<ChatCompletionRequestMessage>,
    pub(in crate::agent) context: crate::provider::ProviderRequestContext,
    pub(in crate::agent) options: crate::provider::ProviderRequestOptions,
    pub(in crate::agent) estimate_fingerprint: Option<blake3::Hash>,
}

impl std::ops::Deref for PreparedModelRequest {
    type Target = [ChatCompletionRequestMessage];

    fn deref(&self) -> &Self::Target {
        &self.messages
    }
}

/// Durable native responses and provenance for live and omitted originals.
/// Source vectors align with original messages, independently of UI aliases.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct NativeReplaySnapshot {
    /// Trusted provenance of the open user turn, kept with the context replay
    /// sidecar so it cannot be inferred from, or injected by, provider text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pending_issue: Option<super::verification::workspace::PendingIssue>,
    pub(crate) records: Vec<crate::provider::NativeReplayRecord>,
    pub(crate) live_bindings: std::collections::BTreeMap<String, crate::provider::ResponseId>,
    pub(crate) source_bindings:
        std::collections::BTreeMap<String, Vec<Option<crate::provider::ResponseId>>>,
}

impl NativeReplaySnapshot {
    /// Verify a stored sidecar before committing a resumed conversation.
    ///
    /// # Errors
    /// Rejects duplicate response records, missing assistant/source rows, or
    /// source vectors which do not align with their original messages.
    pub(crate) fn validate(
        &self,
        messages: &[ChatCompletionRequestMessage],
        ids: &[String],
        sources: &std::collections::HashMap<String, Vec<ChatCompletionRequestMessage>>,
    ) -> anyhow::Result<()> {
        let mut identities = std::collections::HashSet::new();
        for record in &self.records {
            anyhow::ensure!(
                identities.insert((&record.response_id, record.provider_scope.as_str())),
                "duplicate native response identity in session snapshot"
            );
        }
        for key in self.live_bindings.keys() {
            anyhow::ensure!(
                ids.iter().zip(messages).any(|(id, message)| {
                    id == key && matches!(message, ChatCompletionRequestMessage::Assistant(_))
                }),
                "native response binding references missing assistant row {key}"
            );
        }
        for (key, bindings) in &self.source_bindings {
            let originals = sources.get(key).ok_or_else(|| {
                anyhow::anyhow!("native response provenance references missing source {key}")
            })?;
            anyhow::ensure!(
                bindings.len() == originals.len(),
                "native response source {key} has {} entries for {} original rows",
                bindings.len(),
                originals.len()
            );
            anyhow::ensure!(
                bindings.iter().zip(originals).all(|(binding, message)| {
                    binding.is_none()
                        || matches!(message, ChatCompletionRequestMessage::Assistant(_))
                }),
                "native response source {key} binds a non-assistant row"
            );
        }
        Ok(())
    }
}

pub(super) fn format_context_message_id(seq: u64) -> String {
    format!("msg-{seq}")
}

pub(super) fn context_message_seq(id: &str) -> Option<u64> {
    let rest = id.strip_prefix("msg-")?;
    let digits = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Why context compaction is being run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionMode {
    /// The user explicitly requested `/compact`.
    Manual,
    /// The agent is compacting because the prompt would exceed the window.
    Automatic,
}

impl CompactionMode {
    /// Machine-readable label recorded on a repack event, one source for what
    /// was previously two parallel `match request.mode` arms.
    pub(super) fn repack_reason_label(self) -> &'static str {
        match self {
            Self::Manual => "manual-compaction",
            Self::Automatic => "automatic-compaction",
        }
    }

    /// The [`ContextRewriteKind`] a compaction of this mode counts as.
    pub(super) fn rewrite_kind(self) -> ContextRewriteKind {
        match self {
            Self::Manual => ContextRewriteKind::Manual,
            Self::Automatic => ContextRewriteKind::Compaction,
        }
    }
}

/// How the compacted summary was produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionSummarySource {
    /// No mutation was applied; metrics describe the planned rewrite.
    Preview,
    /// A hidden provider call produced the summary.
    Provider,
    /// A deterministic reversible marker was used.
    Deterministic,
    /// No summary row was needed.
    None,
}

/// Which summary strategy context compaction should use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompactionSummaryPolicy {
    /// Ask the provider first, then use a deterministic summary if that fails.
    #[default]
    ProviderThenDeterministic,
    /// Require a provider-produced summary.
    ProviderOnly,
    /// Skip the provider and use the deterministic summary.
    DeterministicOnly,
}

/// Request options for [`Agent::compact_context`].
#[derive(Debug, Clone)]
pub struct CompactionRequest {
    pub mode: CompactionMode,
    pub preview: bool,
    pub target_tokens: Option<usize>,
    pub summary_policy: CompactionSummaryPolicy,
    pub cancellation_token: CancellationToken,
}

impl CompactionRequest {
    pub fn manual(preview: bool, cancellation_token: CancellationToken) -> Self {
        Self {
            mode: CompactionMode::Manual,
            preview,
            target_tokens: None,
            summary_policy: CompactionSummaryPolicy::ProviderThenDeterministic,
            cancellation_token,
        }
    }

    pub fn automatic(target_tokens: usize, cancellation_token: CancellationToken) -> Self {
        Self {
            mode: CompactionMode::Automatic,
            preview: false,
            target_tokens: Some(target_tokens),
            summary_policy: CompactionSummaryPolicy::ProviderThenDeterministic,
            cancellation_token,
        }
    }

    pub fn with_target_tokens(mut self, target_tokens: usize) -> Self {
        self.target_tokens = Some(target_tokens);
        self
    }

    pub fn with_summary_policy(mut self, summary_policy: CompactionSummaryPolicy) -> Self {
        self.summary_policy = summary_policy;
        self
    }
}

/// Auditable result of a context compaction or preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionReport {
    pub mode: CompactionMode,
    pub preview: bool,
    pub summary_source: CompactionSummarySource,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub target_tokens: usize,
    pub before_messages: usize,
    pub after_messages: usize,
    pub messages_omitted: usize,
    pub tool_outputs_stubbed: usize,
    pub summary_source_available: bool,
    pub repacked: bool,
    pub target_reached: bool,
}

impl CompactionReport {
    pub fn has_changes(&self) -> bool {
        self.messages_omitted > 0 || self.tool_outputs_stubbed > 0
    }
}

/// Cumulative session usage exposed to callers (`/ctx`, `/perf`, persistence):
/// real token totals plus priced actual and no-cache costs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct UsageTotals {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cost_micros: Option<u64>,
    pub no_cache_cost_micros: Option<u64>,
    pub input_cache: Option<InputCacheUsage>,
}

/// The provider/model a turn actually ran against. Carried alongside the
/// provider handle (which erases identity behind `dyn Provider`) so each
/// [`UsageTurn`] can be attributed to the model that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ActiveModelIdentity {
    pub provider_id: ConnectionId,
    pub model: String,
}

/// Independent provider-conversation category used for cache accounting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionLaneKind {
    Parent,
    Subagent,
    SelfReview,
    Compaction,
}

impl ExecutionLaneKind {
    pub(crate) const fn as_db_str(self) -> &'static str {
        match self {
            Self::Parent => "parent",
            Self::Subagent => "subagent",
            Self::SelfReview => "self_review",
            Self::Compaction => "compaction",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "parent" => Some(Self::Parent),
            "subagent" => Some(Self::Subagent),
            "self_review" => Some(Self::SelfReview),
            "compaction" => Some(Self::Compaction),
            _ => None,
        }
    }
}

/// Stable identity of one independent provider conversation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExecutionLane {
    pub(crate) kind: ExecutionLaneKind,
    pub(crate) id: String,
}

impl ExecutionLane {
    pub(crate) fn parent(id: impl Into<String>) -> Self {
        Self::new(ExecutionLaneKind::Parent, id)
    }

    pub(crate) fn subagent(id: impl Into<String>) -> Self {
        Self::new(ExecutionLaneKind::Subagent, id)
    }

    pub(crate) fn self_review(id: impl Into<String>) -> Self {
        Self::new(ExecutionLaneKind::SelfReview, id)
    }

    pub(crate) fn compaction(id: impl Into<String>) -> Self {
        Self::new(ExecutionLaneKind::Compaction, id)
    }

    fn new(kind: ExecutionLaneKind, id: impl Into<String>) -> Self {
        let id = id.into();
        debug_assert!(!id.trim().is_empty(), "execution lane id must not be empty");
        Self { kind, id }
    }

    pub(crate) fn label(&self) -> String {
        format!("{}:{}", self.kind.as_db_str(), self.id)
    }
}

impl Default for ExecutionLane {
    fn default() -> Self {
        Self::parent("local")
    }
}

/// Whether a provider response reported usage, omitted it, or was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageTurnStatus {
    Reported,
    Missing,
    Interrupted,
}

impl UsageTurnStatus {
    pub(crate) const fn as_db_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Missing => "missing",
            Self::Interrupted => "interrupted",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Self {
        match value {
            "reported" => Self::Reported,
            "interrupted" => Self::Interrupted,
            _ => Self::Missing,
        }
    }
}

/// Context rewrite that may explain a cache-cold provider turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextRewriteKind {
    #[default]
    None,
    Gc,
    Compaction,
    Manual,
    /// A batched episode eviction replaced one or more closed episodes' whole
    /// message groups with card markers.
    Episode,
}

impl ContextRewriteKind {
    pub(crate) const fn as_db_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gc => "gc",
            Self::Compaction => "compaction",
            Self::Manual => "manual",
            Self::Episode => "episode",
        }
    }

    pub(crate) fn from_db_str(value: &str) -> Self {
        match value {
            "gc" => Self::Gc,
            "compaction" => Self::Compaction,
            "manual" => Self::Manual,
            "episode" => Self::Episode,
            _ => Self::None,
        }
    }

    pub(crate) const fn priority(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Gc => 1,
            Self::Manual => 2,
            Self::Episode => 3,
            Self::Compaction => 4,
        }
    }
}

/// Evidence-based classification of an inspection group's scheduling.
/// Unexplained singletons are not assumed avoidable: the runtime cannot infer
/// what the model knew before seeing the previous result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectionBatchClass {
    Batched,
    Dependent,
    IndependentSerial,
    ConflictForced,
    Unexplained,
}

impl Default for InspectionBatchClass {
    /// `Unexplained` is the honest default: a turn whose diagnostics predate a
    /// field, or whose class was never recorded, must not read as batched work.
    fn default() -> Self {
        Self::Unexplained
    }
}

/// Persisted emission and execution evidence for an inspection turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct InspectionBatchDiagnostics {
    pub emitted_calls: usize,
    pub planned_widths: Vec<usize>,
    pub actual_widths: Vec<usize>,
    pub classification: InspectionBatchClass,
    /// Model-declared dependency; data, never an executable instruction.
    pub dependency_reason: Option<String>,
    pub singleton_streak: usize,
    pub advisory_emitted: bool,
}

fn serialize_optional_reasoning<S>(
    reasoning: &Option<crate::provider::ReasoningSelection>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match reasoning {
        Some(reasoning) => serializer.serialize_some(&reasoning.label()),
        None => serializer.serialize_none(),
    }
}

/// Persisted usage/cache diagnostics for one provider response.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct UsageTurn {
    pub(crate) seq: usize,
    pub(crate) lane_kind: ExecutionLaneKind,
    pub(crate) lane_id: String,
    pub(crate) lane_seq: usize,
    pub(crate) parent_tool_call_id: Option<String>,
    pub(crate) launch_group_id: Option<String>,
    pub(crate) status: UsageTurnStatus,
    pub(crate) finish_reason: Option<crate::provider::FinishReason>,
    pub(crate) reasoning_chars: usize,
    pub(crate) provider_attempts: Vec<ProviderAttemptReport>,
    /// Provider/model this turn ran against. `None` on rows persisted before
    /// per-turn attribution existed (and in tests without a run selection);
    /// analytics fall back to the session's last-used model for those.
    pub(crate) provider_id: Option<String>,
    pub(crate) model: Option<String>,
    /// Reasoning setting that governed this exact provider request. `None` is
    /// reserved for rows persisted before per-turn reasoning attribution.
    #[serde(serialize_with = "serialize_optional_reasoning")]
    pub(crate) effective_reasoning: Option<crate::provider::ReasoningSelection>,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) cache_read_input_tokens: Option<u64>,
    pub(crate) cache_creation_input_tokens: Option<u64>,
    pub(crate) cache_measured_input_tokens: Option<u64>,
    pub(crate) turn_cost_micros: Option<u64>,
    pub(crate) no_cache_cost_micros: Option<u64>,
    pub(crate) estimated_prompt_tokens: Option<usize>,
    pub(crate) estimate_source: Option<TokenCounterKind>,
    pub(crate) estimate_confidence: Option<EstimateConfidence>,
    pub(crate) tool_schema_tokens: Option<usize>,
    pub(crate) tool_schema_hash: Option<String>,
    pub(crate) tool_schema_names: Vec<String>,
    pub(crate) request_body_bytes: Option<usize>,
    pub(crate) request_body_hash: Option<String>,
    pub(crate) cache_mechanism: Option<String>,
    pub(crate) cache_route_fingerprint: Option<String>,
    pub(crate) expected_cacheable_percent: Option<u64>,
    pub(crate) actual_cache_read_percent: Option<u64>,
    pub(crate) local_reusable_prefix_tokens: Option<usize>,
    pub(crate) local_reusable_prefix_percent: Option<u64>,
    pub(crate) cacheable_prefix_tokens: Option<usize>,
    pub(crate) volatile_tail_tokens: Option<usize>,
    pub(crate) context_window_tokens: Option<usize>,
    pub(crate) rewrite_kind: ContextRewriteKind,
    pub(crate) rewrite_saved_tokens: Option<usize>,
    /// The evicted episode a `rewrite_kind == Episode` turn is attributed to,
    /// when exactly one episode caused the batch; `None` for multi-episode
    /// batches (their per-episode deltas live on the episode rows).
    pub(crate) episode_seq: Option<usize>,
    /// Wall-clock time this turn was recorded (real per-request timing; not the
    /// persistence flush time, which is shared across every row of a snapshot).
    pub(crate) created_at_ms: i64,
    /// Total provider request latency, including retries.
    pub(crate) latency_ms: Option<u64>,
    /// Time to first output token (assistant or reasoning delta).
    pub(crate) ttft_ms: Option<u64>,
    /// Fingerprint of the byte-stable system prefix this turn sent; an
    /// adjacent-turn change flags prompt-cache prefix churn.
    pub(crate) prefix_hash: Option<String>,
    pub(crate) inspection_executed: usize,
    pub(crate) inspection_reused: usize,
    pub(crate) inspection_rejected: usize,
    pub(crate) inspection_returned_chars: usize,
    pub(crate) inspection_avoided_chars: usize,
    pub(crate) delegated_parent_overlap: usize,
    pub(crate) inspection_batch: Option<InspectionBatchDiagnostics>,
}

impl UsageTurn {
    /// Keep a child's batching classification and counts, never its free-form
    /// explanation. It may quote material visible only in that checkout.
    pub(super) fn remove_child_inspection_text(&mut self) {
        if let Some(batch) = &mut self.inspection_batch {
            batch.dependency_reason = None;
        }
    }

    pub(crate) fn attach_parent_context(
        &mut self,
        parent_tool_call_id: &str,
        launch_group_id: Option<&str>,
    ) {
        self.parent_tool_call_id = Some(parent_tool_call_id.to_string());
        self.launch_group_id = launch_group_id.map(str::to_string);
    }
}
