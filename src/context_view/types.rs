use std::fmt;

use serde::{Deserialize, Serialize};

use crate::agent::AgentMode;
use crate::provider::{EstimateConfidence, PromptEstimate, PromptEstimator, TokenCounterKind};
use crate::tool::{OutputTruncationContext, ReadEvidence};

use super::*;

/// The role of a context entry, for grouping and colouring in the `/ctx` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextRole {
    System,
    User,
    Assistant,
    Tool,
    ToolSchema,
}

impl ContextRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool result",
            Self::ToolSchema => "tool schemas",
        }
    }
}

/// One message currently in the context window: its role, estimated tokens, and
/// a readable rendering of its content (capped for display).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEntry {
    pub role: ContextRole,
    pub tokens: usize,
    pub text: String,
}

/// Durable category for a human-readable `/ctx` provenance edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextSourceKind {
    ContextMessage,
    ToolCall,
    ToolInput,
    ToolResult,
    SystemPrompt,
    ProjectContext,
    SteeringFile,
    ToolSchema,
    CompactionSource,
    PlanState,
    TodoState,
    ComposerDraft,
    QueuedInput,
    BackgroundTask,
    Framing,
}

/// Human-readable source metadata explaining why a context ledger node exists.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextSourceRef {
    pub kind: ContextSourceKind,
    pub id: String,
    pub label: String,
    pub detail: Option<String>,
    pub restorable: bool,
}

impl ContextSourceRef {
    pub(crate) fn new(
        kind: ContextSourceKind,
        id: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            id: id.into(),
            label: label.into(),
            detail: None,
            restorable: false,
        }
    }

    pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub(crate) fn with_optional_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }

    pub(crate) fn restorable(mut self) -> Self {
        self.restorable = true;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextNodeKind {
    SystemRoot,
    ChatRoot,
    ToolsRoot,
    ToolSchemasRoot,
    PendingRoot,
    NotSentRoot,
    Persona,
    ProjectEnvironment,
    VolatileState,
    ProjectInstructions,
    SteeringFile,
    /// The advertised skills, or one of them.
    SkillsIndex,
    /// The advertised subagents, or one of them.
    SubagentsIndex,
    RepoMap,
    MemoryIndex,
    Summary,
    ChatMessage,
    /// Saved memories recalled into the conversation.
    RecalledMemory,
    /// A note bonsai added to the conversation by itself.
    HarnessNote,
    /// A picture a tool returned, carried by its own message.
    ToolImage,
    Attachment,
    Mention,
    ToolCall,
    ToolInput,
    ToolResult,
    Stdout,
    Stderr,
    OutputText,
    ReadFreshness,
    Diff,
    Image,
    TruncationFile,
    TaskStatus,
    ToolSchema,
    Background,
    PlanState,
    TodoState,
    QueuedInput,
    ComposerDraft,
    FramingAdjustment,
}

impl ContextNodeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::SystemRoot => "system",
            Self::ChatRoot => "chat",
            Self::ToolsRoot => "tools",
            Self::ToolSchemasRoot => "tool schemas",
            Self::PendingRoot => "pending",
            Self::NotSentRoot => "not sent",
            Self::Persona => "persona",
            Self::ProjectEnvironment => "project",
            Self::VolatileState => "volatile",
            Self::ProjectInstructions => "instructions",
            Self::SteeringFile => "steering",
            Self::SkillsIndex => "skills",
            Self::SubagentsIndex => "subagents",
            Self::RepoMap => "repository map",
            Self::MemoryIndex | Self::RecalledMemory => "memory",
            Self::HarnessNote => "note",
            Self::ToolImage => "tool image",
            Self::Summary => "summary",
            Self::ChatMessage => "chat",
            Self::Attachment => "attachment",
            Self::Mention => "mention",
            Self::ToolCall => "tool call",
            Self::ToolInput => "tool input",
            Self::ToolResult => "tool result",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::OutputText => "output text",
            Self::ReadFreshness => "freshness",
            Self::Diff => "diff",
            Self::Image => "image",
            Self::TruncationFile => "truncation",
            Self::TaskStatus => "task status",
            Self::ToolSchema => "tool schema",
            Self::Background => "background",
            Self::PlanState => "plan",
            Self::TodoState => "todo",
            Self::QueuedInput => "queued",
            Self::ComposerDraft => "draft",
            Self::FramingAdjustment => "framing",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextInclusion {
    Included,
    PendingNextTurn,
    NotSent,
    Adjustment,
}

impl ContextInclusion {
    pub fn label(self) -> &'static str {
        match self {
            Self::Included => "sent",
            Self::PendingNextTurn => "pending",
            Self::NotSent => "not sent",
            Self::Adjustment => "adjustment",
        }
    }

    pub(crate) fn counts_toward_prompt(self) -> bool {
        matches!(
            self,
            Self::Included | Self::PendingNextTurn | Self::Adjustment
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextControlState {
    pub pinned: bool,
    pub drop_next_turn: bool,
    pub stubbed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stub_reason: Option<ContextStubReason>,
}

impl ContextControlState {
    pub fn is_active(self) -> bool {
        self.pinned || self.drop_next_turn || self.stubbed
    }
}

/// One recorded context-compaction event, surfaced in the `/ctx` compaction
/// history and persisted per session. Token figures use the same estimates the
/// compaction loop runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompactionEvent {
    /// 1-based ordinal within the session.
    pub seq: usize,
    /// Wall-clock time the compaction was applied (epoch milliseconds).
    pub occurred_at_ms: i64,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub messages_omitted: usize,
    pub tool_outputs_stubbed: usize,
    /// Whether the omitted/stubbed originals remain restorable via `/ctx`.
    pub summary_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repack_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repack_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_hash_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_hash_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cacheable_prefix_tokens_before: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cacheable_prefix_tokens_after: Option<usize>,
}

/// Lightweight mirror of one episode ledger row for `ContextReport` (`/ctx`
/// modal and the `/episodes` command). Labels are the persisted db strings so
/// this stays a plain view type with no dependency on the episode module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpisodeReport {
    /// 1-based ordinal within the session.
    pub seq: usize,
    pub title: String,
    pub status_label: String,
    pub close_reason_label: Option<String>,
    /// Opening user message, one line.
    pub goal: String,
    /// Compact historical outcome for the inspector. Never include archive bodies.
    pub card: String,
    /// First few paths referenced by the task, including reads.
    pub paths: Vec<String>,
    /// Message count while the span still resolves in live context.
    pub live_span_messages: Option<usize>,
    pub evicted_tokens: Option<usize>,
    pub recall_count: usize,
    pub archived_messages: usize,
    pub completable: bool,
    pub repaired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContextStubReason {
    User,
    SupersededRead,
    OldSuccessfulToolOutput,
}

impl ContextStubReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user stubbed",
            Self::SupersededRead => "superseded read",
            Self::OldSuccessfulToolOutput => "old successful output",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextControlAction {
    TogglePin,
    ToggleDropNextTurn,
    ToggleStub,
    RestoreSummarySource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextUsageReconciliation {
    pub estimated_prompt_tokens: usize,
    pub actual_prompt_tokens: u32,
    pub actual_completion_tokens: u32,
    pub provider_delta_tokens: i64,
    pub estimate_source: TokenCounterKind,
    pub estimate_confidence: EstimateConfidence,
}

/// The serialized report uses the canonical ledger row, with a display
/// label for the request's reasoning selection.
pub use crate::agent::UsageTurn as UsageTurnReport;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContextNodeId(String);

impl ContextNodeId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    pub fn contains(&self, needle: &str) -> bool {
        self.0.contains(needle)
    }

    pub(crate) fn message(index: usize) -> Self {
        Self(format!("msg-{index}"))
    }

    pub(crate) fn tool(call_id: &str) -> Self {
        Self(format!("tool-{call_id}"))
    }

    pub(crate) fn tool_child(call_id: &str, suffix: &str) -> Self {
        Self(format!("tool-{call_id}-{suffix}"))
    }

    pub(crate) fn raw(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub(crate) fn child(&self, suffix: &str) -> Self {
        Self(format!("{}-{suffix}", self.0))
    }
}

impl fmt::Display for ContextNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ContextNodeId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for ContextNodeId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl From<String> for ContextNodeId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<ContextNodeId> for String {
    fn from(value: ContextNodeId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextNode {
    pub id: ContextNodeId,
    pub kind: ContextNodeKind,
    pub inclusion: ContextInclusion,
    pub role: Option<ContextRole>,
    pub label: String,
    pub tokens: usize,
    pub chars: usize,
    pub bytes: usize,
    pub source: TokenCounterKind,
    pub confidence: EstimateConfidence,
    pub preview: String,
    pub sources: Vec<ContextSourceRef>,
    pub children: Vec<ContextNode>,
}

/// How a ledger row is grouped and counted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NodeClassification {
    pub(crate) kind: ContextNodeKind,
    pub(crate) inclusion: ContextInclusion,
    pub(crate) role: Option<ContextRole>,
}

impl ContextNode {
    pub(crate) fn leaf(
        id: impl Into<ContextNodeId>,
        classification: NodeClassification,
        label: impl Into<String>,
        tokens: usize,
        text: &str,
        token_metadata: ContextTokenMetadata,
    ) -> Self {
        Self {
            id: id.into(),
            kind: classification.kind,
            inclusion: classification.inclusion,
            role: classification.role,
            label: label.into(),
            tokens,
            chars: text.chars().count(),
            bytes: text.len(),
            source: token_metadata.source,
            confidence: token_metadata.confidence,
            preview: context_preview(text),
            sources: Vec::new(),
            children: Vec::new(),
        }
    }

    pub(crate) fn parent(
        id: impl Into<ContextNodeId>,
        classification: NodeClassification,
        label: impl Into<String>,
        tokens: usize,
        text: &str,
        token_metadata: ContextTokenMetadata,
        children: Vec<ContextNode>,
    ) -> Self {
        Self {
            children,
            ..Self::leaf(id, classification, label, tokens, text, token_metadata)
        }
    }

    pub(crate) fn with_source(mut self, source: ContextSourceRef) -> Self {
        self.sources.push(source);
        self
    }

    pub(crate) fn with_sources(
        mut self,
        sources: impl IntoIterator<Item = ContextSourceRef>,
    ) -> Self {
        self.sources.extend(sources);
        self
    }

    pub fn counted_tokens(&self) -> usize {
        if self.inclusion.counts_toward_prompt() {
            self.tokens
        } else {
            0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextTokenMetadata {
    pub(crate) source: TokenCounterKind,
    pub(crate) confidence: EstimateConfidence,
}

impl ContextTokenMetadata {
    pub(crate) fn from_estimate(estimate: &PromptEstimate) -> Self {
        Self {
            source: estimate.source,
            confidence: estimate.confidence,
        }
    }
}

/// Group of values that repeat as trailing parameters in every `*_children`
/// function. Constructed once at the dispatch site and passed by reference
/// so builders can absorb `inclusion`, `row_metadata`, and the default source.
#[derive(Debug, Clone)]
pub(crate) struct NodeBuildContext<'a> {
    pub(crate) row_metadata: ContextTokenMetadata,
    pub(crate) estimator: &'a PromptEstimator,
    pub(crate) inclusion: ContextInclusion,
    pub(crate) source: ContextSourceRef,
}

impl<'a> NodeBuildContext<'a> {
    /// Build a leaf node, absorbing `self.inclusion`, `self.row_metadata`,
    /// and `self.source`.
    pub(crate) fn leaf(
        &self,
        id: impl Into<ContextNodeId>,
        kind: ContextNodeKind,
        role: Option<ContextRole>,
        label: impl Into<String>,
        tokens: usize,
        text: &str,
    ) -> ContextNode {
        ContextNode::leaf(
            id,
            crate::context_view::NodeClassification {
                kind,
                inclusion: self.inclusion,
                role,
            },
            label,
            tokens,
            text,
            self.row_metadata,
        )
        .with_source(self.source.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPreviewUserInput {
    pub id: Option<u64>,
    pub text: String,
    pub mode: AgentMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextPreviewInput {
    pub composer_draft: Option<String>,
    pub queued_inputs: Vec<ContextPreviewUserInput>,
    pub plan_markdown: Option<String>,
    pub todo_markdown: Option<String>,
    pub target_mode: Option<AgentMode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingContextMessage {
    pub(crate) index: usize,
    pub(crate) label: String,
    pub(crate) kind: ContextNodeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolContextDetail {
    pub(crate) call_id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) read_evidence: Option<ReadEvidence>,
    pub(crate) result: ToolContextResult,
    /// The `call_id` this detail's result points at, when `result` is a read-reuse
    /// pointer rather than real content. Structural so pointer detection
    /// and target lookup never re-parse the human-readable pointer sentence in
    /// `result`, which describes the same target but is free to reword.
    pub(crate) reuse_target_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToolContextResult {
    Text {
        rendered: String,
    },
    Command {
        rendered: String,
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
        timed_out: bool,
        truncation: Option<OutputTruncationContext>,
    },
    BackgroundTaskStarted {
        task_id: String,
        message: String,
    },
    SubagentStarted {
        subtask_id: String,
        message: String,
    },
    Edit {
        summary: String,
        diff_preview: String,
    },
    Image {
        description: String,
        image: ToolImageContext,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolImageContext {
    pub(crate) mime_type: String,
    pub(crate) base64_bytes: usize,
}
