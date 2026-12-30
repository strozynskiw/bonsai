use std::collections::{HashMap, HashSet};

use async_openai::types::chat::{
    ChatCompletionRequestMessage, ChatCompletionRequestUserMessageArgs, ChatCompletionTool,
};

use crate::context::ProjectContextSnapshot;
use crate::provider::{
    EstimateConfidence, InputCacheUsage, PromptEstimate, PromptEstimator, ProviderRequestPreview,
    TokenCounterKind,
};
use crate::tool::ReadEvidence;

pub(crate) mod cache_diagnosis;
mod control_id;
mod ledger;
mod overview;
pub(crate) mod telemetry;
mod tool_args;
mod types;

pub(crate) use control_id::*;
pub(crate) use ledger::*;
pub(crate) use overview::{
    CategoryUsage, ContextCategory, ContextEdit, ContextHint, ContextItem, ContextOverview,
    call_target, estimate_note,
};
pub(crate) use tool_args::*;
pub use types::{
    CompactionEvent, ContextControlAction, ContextControlState, ContextEntry, ContextInclusion,
    ContextNode, ContextNodeId, ContextNodeKind, ContextPreviewInput, ContextPreviewUserInput,
    ContextRole, ContextSourceKind, ContextSourceRef, ContextStubReason,
    ContextUsageReconciliation, EpisodeReport, UsageTurnReport,
};
pub(crate) use types::{
    ContextTokenMetadata, NodeBuildContext, NodeClassification, PendingContextMessage,
    ToolContextDetail, ToolContextResult, ToolImageContext,
};

/// One discontinuity in a persisted compaction event sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompactionSequenceDiagnostic {
    pub(crate) expected_seq: usize,
    pub(crate) observed_seq: usize,
}

impl CompactionSequenceDiagnostic {
    pub(crate) fn message(self) -> String {
        if self.observed_seq > self.expected_seq {
            let missing_end = self.observed_seq.saturating_sub(1);
            let missing = if missing_end == self.expected_seq {
                format!("#{}", self.expected_seq)
            } else {
                format!("#{}–#{missing_end}", self.expected_seq)
            };
            format!(
                "compaction ledger gap: missing {missing} before #{}; persisted ordinals were preserved",
                self.observed_seq
            )
        } else {
            format!(
                "compaction ledger order anomaly: expected #{}, found #{}; persisted ordinals were preserved",
                self.expected_seq, self.observed_seq
            )
        }
    }
}

pub(crate) fn compaction_sequence_diagnostics(
    events: &[CompactionEvent],
) -> Vec<CompactionSequenceDiagnostic> {
    let mut expected_seq = 1usize;
    let mut diagnostics = Vec::new();
    for event in events {
        if event.seq != expected_seq {
            diagnostics.push(CompactionSequenceDiagnostic {
                expected_seq,
                observed_seq: event.seq,
            });
        }
        expected_seq = expected_seq.max(event.seq.saturating_add(1));
    }
    diagnostics
}

pub(crate) fn next_compaction_sequence(events: &[CompactionEvent]) -> Option<usize> {
    events
        .iter()
        .map(|event| event.seq)
        .max()
        .map_or(Some(1), |seq| seq.checked_add(1))
}

/// A snapshot of everything that fills the context window — the actual entries
/// the model sees (post-compaction), each with content readable in `/ctx`.
/// Token figures are estimates (the same char/4 heuristic the agent loop uses
/// for compaction) — exact provider-reported counts are not surfaced here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextReport {
    pub budget_tokens: usize,
    /// What the model allows and the user chose, when that set the budget.
    pub(crate) sizes: Option<crate::context_size::ContextSizes>,
    /// Prompt size at which the agent compacts by itself.
    pub auto_compaction_tokens: usize,
    pub entries: Vec<ContextEntry>,
    pub ledger: Vec<ContextNode>,
    pub estimate_source: TokenCounterKind,
    pub estimate_confidence: EstimateConfidence,
    pub prompt_estimate_tokens: usize,
    pub tool_schema_tokens: usize,
    /// Tools the agent can load during a run. Their definitions are not in
    /// the prompt until then, so they have no size here.
    pub on_demand_tools: Vec<String>,
    pub cacheable_prefix_tokens: usize,
    pub volatile_tail_tokens: usize,
    /// Real prompt/completion tokens from the last turn, if the provider
    /// reported them (otherwise the figures above are char/4 estimates).
    pub last_prompt_tokens: Option<u32>,
    pub last_completion_tokens: Option<u32>,
    pub last_input_cache: Option<InputCacheUsage>,
    pub last_turn_cost_micros: Option<u64>,
    /// Prompt-cache savings (full-rate cost minus cache-aware cost) for the last
    /// turn and the session, when priced.
    pub last_turn_savings_micros: Option<u64>,
    /// Cumulative real token usage across the session.
    pub session_prompt_tokens: u64,
    pub session_completion_tokens: u64,
    pub session_input_cache: Option<InputCacheUsage>,
    pub session_cost_micros: Option<u64>,
    pub session_savings_micros: Option<u64>,
    pub controls: HashMap<String, ContextControlState>,
    pub summary_sources: HashSet<String>,
    /// Per-session compaction history, oldest first, for the `/ctx` view.
    pub compaction_events: Vec<CompactionEvent>,
    /// Episode ledger rows, oldest first (dark behind `BONSAI_EPISODES`;
    /// empty when the feature is unwired).
    pub episodes: Vec<EpisodeReport>,
    /// Per-provider-response usage diagnostics, oldest first, for `/cost`.
    pub usage_turns: std::sync::Arc<Vec<UsageTurnReport>>,
    pub(crate) usage_session: Option<crate::storage::SessionId>,
    pub(crate) session_no_cache_cost_micros: Option<u64>,
    pub payload_preview: Option<ProviderRequestPreview>,
    pub reconciliation: Option<ContextUsageReconciliation>,
}

impl ContextReport {
    pub fn used_tokens(&self) -> usize {
        if self.prompt_estimate_tokens > 0 {
            self.prompt_estimate_tokens
        } else {
            self.entries.iter().map(|e| e.tokens).sum()
        }
    }

    /// The window by category as plain text, for `bonsai -p /ctx`.
    pub(crate) fn summary_text(&self) -> String {
        use crate::util::format::format_tokens_k;
        let overview = ContextOverview::from_report(self);
        let row = |label: &str, tokens: usize| {
            format!(
                "  {label:<22}{:>8}{:>6}",
                format_tokens_k(tokens),
                overview.share(tokens)
            )
        };
        let mut lines = vec![format!(
            "Context: about {} of {} tokens ({})",
            format_tokens_k(overview.used),
            format_tokens_k(overview.limit),
            overview.share(overview.used),
        )];
        lines.extend(
            overview
                .categories
                .iter()
                .map(|group| row(group.category.label(), group.tokens)),
        );
        lines.push(row("Free space", overview.free()));
        lines.push(format!(
            "Compacts by itself at {} tokens.",
            format_tokens_k(overview.compact_at)
        ));
        lines.extend(cache_diagnosis::consecutive_cache_regression(self));
        lines.join("\n")
    }

    pub fn tokens_for(&self, role: ContextRole) -> usize {
        self.entries
            .iter()
            .filter(|e| e.role == role)
            .map(|e| e.tokens)
            .sum()
    }

    pub fn message_count(&self) -> usize {
        self.entries.len()
    }

    pub fn last_input_tokens(&self) -> Option<u64> {
        self.last_prompt_tokens.map(|prompt_tokens| {
            self.last_input_cache
                .map(|cache| cache.total_input_tokens)
                .unwrap_or(u64::from(prompt_tokens))
                .max(u64::from(prompt_tokens))
        })
    }

    pub fn session_input_tokens(&self) -> u64 {
        self.session_input_cache
            .map(|cache| cache.total_input_tokens)
            .unwrap_or(self.session_prompt_tokens)
            .max(self.session_prompt_tokens)
    }

    /// Distinct models that ran a turn with reported usage but no price — the
    /// reason a session's cost is only partial. First-seen order. A model whose
    /// catalog entry prices it at `$0` (free tier) is *priced*, not unpriced, so
    /// it never appears here. Drives the "partial cost" marker so a frozen dollar
    /// figure can never masquerade as a stopped counter.
    pub fn unpriced_models(&self) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for turn in self.usage_turns.iter() {
            let reported = turn.prompt_tokens.is_some() || turn.completion_tokens.is_some();
            if reported
                && turn.turn_cost_micros.is_none()
                && let Some(model) = &turn.model
                && !seen.iter().any(|known| known == model)
            {
                seen.push(model.clone());
            }
        }
        seen
    }

    /// The session has some known cost but at least one turn ran unpriced, so
    /// the total is a lower bound, not exact.
    pub fn session_cost_is_partial(&self) -> bool {
        self.session_cost_micros.is_some() && !self.unpriced_models().is_empty()
    }

    pub fn default_expanded_node_ids(&self) -> HashSet<String> {
        self.ledger
            .iter()
            .filter(|node| !node.children.is_empty())
            .map(|node| node.id.as_str().to_string())
            .collect()
    }

    pub fn visible_node_ids(&self, expanded: &HashSet<String>) -> Vec<String> {
        let mut ids = Vec::new();
        for node in &self.ledger {
            collect_visible_node_ids(node, expanded, &mut ids);
        }
        ids
    }

    pub fn control_for(&self, node_id: &str) -> ContextControlState {
        self.controls
            .get(&canonical_context_control_id(node_id))
            .copied()
            .unwrap_or_default()
    }

    pub fn summary_source_available(&self, node_id: &str) -> bool {
        self.summary_sources
            .contains(&canonical_context_control_id(node_id))
    }
}

fn collect_visible_node_ids(node: &ContextNode, expanded: &HashSet<String>, ids: &mut Vec<String>) {
    ids.push(node.id.as_str().to_string());
    if expanded.contains(node.id.as_str()) {
        for child in &node.children {
            collect_visible_node_ids(child, expanded, ids);
        }
    }
}

/// Per-entry display cap so a large tool result can't make the `/ctx` modal
/// unscrollably long; the header still shows the real token estimate.
const CONTEXT_ENTRY_PREVIEW_CHARS: usize = 4_000;

pub(crate) fn user_request_message(text: &str) -> Option<ChatCompletionRequestMessage> {
    ChatCompletionRequestUserMessageArgs::default()
        .content(text)
        .build()
        .ok()
        .map(ChatCompletionRequestMessage::User)
}

pub(crate) fn background_context_label(message: &str) -> String {
    if is_background_status_text(message) {
        "Background task status".to_string()
    } else if is_background_context_text(message) {
        "Background task output".to_string()
    } else {
        "Background context".to_string()
    }
}

pub(crate) fn is_background_context_text(message: &str) -> bool {
    const CANONICAL_SOURCES: [&str; 7] = [
        "source=\"background command completion\"",
        "source=\"background subagent completion\"",
        "source=\"interactive terminal update\"",
        "source=\"running background command status\"",
        "source=\"running interactive terminal status\"",
        "source=\"live interactive terminal state\"",
        "source=\"running background subagent status\"",
    ];

    CANONICAL_SOURCES
        .iter()
        .any(|source| message.contains(source))
        // Retain support for persisted sessions created before the canonical
        // untrusted runtime frame was introduced.
        || message.contains("[Untrusted background command output]")
        || message.contains("[Untrusted background task status]")
}

fn is_background_status_text(message: &str) -> bool {
    message.contains("source=\"running background command status\"")
        || message.contains("source=\"running interactive terminal status\"")
        || message.contains("source=\"live interactive terminal state\"")
        || message.contains("source=\"running background subagent status\"")
        || message.contains("[Untrusted background task status]")
}

#[cfg(test)]
mod background_context_tests {
    use super::{background_context_label, is_background_context_text};

    #[test]
    fn canonical_runtime_sources_remain_background_context() {
        let output = "<<<untrusted-content source=\"background subagent completion\">>>\nresult";
        let status =
            "<<<untrusted-content source=\"running background command status\">>>\nrunning";

        assert!(is_background_context_text(output));
        assert_eq!(background_context_label(output), "Background task output");
        assert!(is_background_context_text(status));
        assert_eq!(background_context_label(status), "Background task status");
        assert!(!is_background_context_text("ordinary human request"));
    }
}

#[cfg(test)]
mod compaction_sequence_tests {
    use super::{CompactionEvent, compaction_sequence_diagnostics, next_compaction_sequence};

    #[test]
    fn legacy_gaps_are_diagnosed_without_renumbering_events() {
        let events = vec![
            CompactionEvent {
                seq: 1,
                ..CompactionEvent::default()
            },
            CompactionEvent {
                seq: 3,
                ..CompactionEvent::default()
            },
        ];

        let diagnostics = compaction_sequence_diagnostics(&events);

        assert_eq!(
            events.iter().map(|event| event.seq).collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].expected_seq, 2);
        assert_eq!(diagnostics[0].observed_seq, 3);
    }

    #[test]
    fn next_sequence_advances_past_the_highest_legacy_ordinal() {
        let events = vec![
            CompactionEvent {
                seq: 1,
                ..CompactionEvent::default()
            },
            CompactionEvent {
                seq: 4,
                ..CompactionEvent::default()
            },
        ];

        assert_eq!(next_compaction_sequence(&events), Some(5));
    }
}

pub(crate) fn context_preview(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() > CONTEXT_ENTRY_PREVIEW_CHARS {
        let cut = text
            .chars()
            .take(CONTEXT_ENTRY_PREVIEW_CHARS)
            .collect::<String>();
        let remaining = text.chars().count() - CONTEXT_ENTRY_PREVIEW_CHARS;
        format!("{cut}\n…(+{remaining} more chars)")
    } else {
        text.to_string()
    }
}

fn context_message_source(
    id: &str,
    role: ContextRole,
    pending: Option<&PendingContextMessage>,
) -> ContextSourceRef {
    if let Some(pending) = pending {
        let kind = match pending.kind {
            ContextNodeKind::ComposerDraft => ContextSourceKind::ComposerDraft,
            ContextNodeKind::QueuedInput => ContextSourceKind::QueuedInput,
            ContextNodeKind::Background => ContextSourceKind::BackgroundTask,
            _ => ContextSourceKind::ContextMessage,
        };
        return ContextSourceRef::new(kind, id.to_string(), pending.label.clone())
            .with_detail("pending");
    }
    ContextSourceRef::new(
        ContextSourceKind::ContextMessage,
        id.to_string(),
        format!("context message {id}"),
    )
    .with_detail(role.label())
}

fn compaction_source(id: &str, message_count: usize) -> ContextSourceRef {
    let noun = if message_count == 1 {
        "message"
    } else {
        "messages"
    };
    ContextSourceRef::new(
        ContextSourceKind::CompactionSource,
        id,
        "compaction originals",
    )
    .with_detail(format!("{message_count} original {noun}"))
    .restorable()
}

fn dedupe_sources(sources: impl IntoIterator<Item = ContextSourceRef>) -> Vec<ContextSourceRef> {
    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for source in sources {
        if seen.insert(source.clone()) {
            deduped.push(source);
        }
    }
    deduped
}

fn child_sources(children: &[ContextNode]) -> Vec<ContextSourceRef> {
    dedupe_sources(
        children
            .iter()
            .flat_map(|child| child.sources.iter().cloned()),
    )
}

fn annotate_summary_sources(nodes: &mut [ContextNode], counts: &HashMap<String, usize>) {
    for node in nodes {
        annotate_summary_sources_for_node(node, counts);
    }
}

fn annotate_summary_sources_for_node(
    node: &mut ContextNode,
    counts: &HashMap<String, usize>,
) -> Vec<ContextSourceRef> {
    let mut sources = node.sources.clone();
    for child in &mut node.children {
        sources.extend(annotate_summary_sources_for_node(child, counts));
    }
    let id = canonical_context_control_id(node.id.as_str());
    if let Some(message_count) = counts.get(&id).copied() {
        sources.push(compaction_source(&id, message_count));
    }
    node.sources = dedupe_sources(sources);
    node.sources.clone()
}

pub(crate) fn system_project_context_text<'a>(
    system_text: &'a str,
    persona: &str,
) -> Option<&'a str> {
    let suffix = system_text.strip_prefix(persona)?;
    let project_text = suffix.strip_prefix("\n\n# Project context\n\n")?;
    (!project_text.trim().is_empty()).then_some(project_text)
}

pub(crate) fn add_framing_adjustment(
    ledger: &mut Vec<ContextNode>,
    prompt_estimate_tokens: usize,
    estimate: &PromptEstimate,
) {
    let counted = ledger
        .iter()
        .map(ContextNode::counted_tokens)
        .sum::<usize>();
    if prompt_estimate_tokens == counted {
        return;
    }
    if prompt_estimate_tokens < counted {
        let difference = counted - prompt_estimate_tokens;
        ledger.push(ContextNode::leaf(
            ContextNodeId::raw("framing-adjustment"),
            NodeClassification {
kind: ContextNodeKind::FramingAdjustment,
inclusion: ContextInclusion::Adjustment,
role: None,
},
            format!("Provider framing/tokenizer delta -{difference}"),
            0,
            &format!("Prepared request estimate {prompt_estimate_tokens} is {difference} below the local per-row allocation {counted}; the request estimate remains the reported total."),
            ContextTokenMetadata::from_estimate(estimate),
        ));
        return;
    }
    let delta = prompt_estimate_tokens - counted;
    ledger.push(ContextNode::leaf(
        ContextNodeId::raw("framing-adjustment"),
        NodeClassification {
            kind: ContextNodeKind::FramingAdjustment,
            inclusion: ContextInclusion::Adjustment,
            role: None,
        },
        "Provider framing/tokenizer delta",
        delta,
        "Difference between per-row report counts and the provider preflight estimate.",
        ContextTokenMetadata::from_estimate(estimate),
    ));
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NativeMessageBudget {
    pub(crate) reasoning_tokens: usize,
    pub(crate) opaque_reserve_tokens: usize,
    pub(crate) opaque_cost_unknown: bool,
}

pub(crate) struct ContextLedgerBuildInput<'a> {
    pub(crate) messages: &'a [ChatCompletionRequestMessage],
    pub(crate) message_ids: &'a [String],
    pub(crate) message_tokens: &'a [usize],
    pub(crate) native_message_budgets: &'a HashMap<usize, NativeMessageBudget>,
    pub(crate) tools: &'a [ChatCompletionTool],
    pub(crate) estimate: &'a PromptEstimate,
    pub(crate) row_metadata: ContextTokenMetadata,
    pub(crate) base_message_count: usize,
    pub(crate) pending_by_index: &'a HashMap<usize, &'a PendingContextMessage>,
    pub(crate) preview: &'a ContextPreviewInput,
    pub(crate) persona: &'a str,
    pub(crate) project_context: Option<&'a ProjectContextSnapshot>,
    pub(crate) prompt_estimator: &'a PromptEstimator,
    pub(crate) tool_context_details: &'a HashMap<String, ToolContextDetail>,
    pub(crate) mention_read_evidence: &'a HashMap<String, Vec<ReadEvidence>>,
    pub(crate) summary_source_counts: &'a HashMap<String, usize>,
    pub(crate) message_inclusions: &'a HashMap<usize, ContextInclusion>,
}

pub(crate) fn context_ledger_for_messages(input: ContextLedgerBuildInput<'_>) -> Vec<ContextNode> {
    let mut system_nodes = Vec::new();
    let mut chat_nodes = Vec::new();
    let mut pending_nodes = Vec::new();
    let mut tool_calls = ToolLedgerCalls::default();
    let mut counters = MessageCounters::default();

    for (index, message) in input.messages.iter().enumerate() {
        let tokens = input.message_tokens.get(index).copied().unwrap_or(0);
        let (role, text) = describe_message_full(message);
        let pending = input.pending_by_index.get(&index).copied();
        let id = input
            .message_ids
            .get(index)
            .cloned()
            .unwrap_or_else(|| ContextNodeId::message(index).into_string());
        let message_source = context_message_source(&id, role, pending);
        let inclusion = if pending.is_some() || index >= input.base_message_count {
            ContextInclusion::PendingNextTurn
        } else {
            input
                .message_inclusions
                .get(&index)
                .copied()
                .unwrap_or(ContextInclusion::Included)
        };

        let mut tool_input_tokens = 0usize;
        let in_conversation = matches!(
            inclusion,
            ContextInclusion::Included | ContextInclusion::NotSent
        );
        if in_conversation && let Some(calls) = assistant_tool_calls(message) {
            for call in calls {
                tool_input_tokens = tool_input_tokens.saturating_add(tool_calls.record_input(
                    call,
                    inclusion,
                    input.row_metadata,
                    input.prompt_estimator,
                    message_source.clone(),
                ));
            }
        }

        if in_conversation && role == ContextRole::Tool {
            tool_calls.record_output(message, inclusion, tokens, &input, message_source);
            continue;
        }

        let (kind, label) = if let Some(pending) = pending {
            (pending.kind, pending.label.clone())
        } else {
            classify_message(
                message,
                role,
                index,
                &text,
                tool_calls.output_count() + 1,
                &mut counters,
            )
        };
        let id = ContextNodeId::raw(id);
        let mut children = message_children(
            &input,
            LedgerMessage {
                id: &id,
                message,
                role,
                kind,
                index,
                text: &text,
                inclusion,
                message_source: &message_source,
            },
        );
        if let Some(native) = input.native_message_budgets.get(&index) {
            if native.reasoning_tokens > 0 {
                children.push(ContextNode::leaf(
                    id.child("native-reasoning"),
                    NodeClassification {
kind: ContextNodeKind::OutputText,
inclusion,
role: Some(role),
},
                    "Native reasoning",
                    native.reasoning_tokens,
                    "Plaintext reasoning retained in the provider request; its local allocation is an estimate.",
                    input.row_metadata,
                ).with_source(message_source.clone()));
            }
            if native.opaque_reserve_tokens > 0 || native.opaque_cost_unknown {
                children.push(ContextNode::leaf(
                    id.child("native-opaque-allowance"),
                    NodeClassification {
kind: ContextNodeKind::FramingAdjustment,
inclusion,
role: Some(role),
},
                    "Opaque reasoning allowance",
                    native.opaque_reserve_tokens,
                    if native.opaque_cost_unknown {
                        "Local fallback allowance: native reasoning has no output measurement or original output ceiling, so a full context window is reserved. A remote count replaces this allowance in the request total."
                    } else {
                        "Local fallback allowance from the original output measurement or output ceiling, counted once for this response. A remote count replaces it in the request total; ciphertext length is not a token count."
                    },
                    ContextTokenMetadata { source: input.row_metadata.source, confidence: EstimateConfidence::Low },
                ).with_source(message_source.clone()));
            }
        }

        if role == ContextRole::Assistant
            && children.is_empty()
            && assistant_tool_calls(message).is_some()
            && in_conversation
        {
            continue;
        }

        // Tool arguments already have an allocation in the tools ledger.
        // Subtract only from the ordinary assistant portion: pretty arguments
        // can exceed the typed estimate, but native and visible child costs
        // must remain intact.
        let native_tokens = input
            .native_message_budgets
            .get(&index)
            .map_or(0, |native| {
                native
                    .reasoning_tokens
                    .saturating_add(native.opaque_reserve_tokens)
            });
        let child_tokens = children
            .iter()
            .filter(|child| child.inclusion.counts_toward_prompt())
            .fold(0usize, |total, child| total.saturating_add(child.tokens));
        let tokens = tokens
            .saturating_sub(native_tokens)
            .saturating_sub(tool_input_tokens)
            .saturating_add(native_tokens)
            .max(child_tokens);

        let node = message_node_with_framing(
            ContextNode::parent(
                id,
                NodeClassification {
                    kind,
                    inclusion,
                    role: Some(role),
                },
                label.clone(),
                tokens,
                &text,
                input.row_metadata,
                children,
            )
            .with_source(message_source),
        );
        match inclusion {
            ContextInclusion::PendingNextTurn => pending_nodes.push(node),
            ContextInclusion::Included
            | ContextInclusion::Adjustment
            | ContextInclusion::NotSent => match role {
                ContextRole::System => system_nodes.push(node),
                ContextRole::User | ContextRole::Assistant => chat_nodes.push(node),
                ContextRole::Tool => tool_calls.push_orphan_result(node),
                ContextRole::ToolSchema => {}
            },
        }
    }

    let schema_nodes = if input.tools.is_empty() {
        Vec::new()
    } else {
        vec![tool_schema_node(
            input.tools,
            input.estimate,
            input.row_metadata,
            input.prompt_estimator,
        )]
    };
    // Every root aggregates the same way; the table keeps them in display
    // order and an empty group simply contributes no root.
    let roots = [
        (
            "root-system",
            ContextNodeKind::SystemRoot,
            ContextInclusion::Included,
            Some(ContextRole::System),
            "System",
            system_nodes,
        ),
        (
            "root-chat",
            ContextNodeKind::ChatRoot,
            ContextInclusion::Included,
            None,
            "Chat",
            chat_nodes,
        ),
        (
            "root-tools",
            ContextNodeKind::ToolsRoot,
            ContextInclusion::Included,
            Some(ContextRole::Tool),
            "Tools",
            tool_calls.into_nodes(),
        ),
        (
            "root-tool-schemas",
            ContextNodeKind::ToolSchemasRoot,
            ContextInclusion::Included,
            Some(ContextRole::ToolSchema),
            "Tool schemas",
            schema_nodes,
        ),
        (
            "root-pending",
            ContextNodeKind::PendingRoot,
            ContextInclusion::PendingNextTurn,
            None,
            "Pending next turn",
            pending_nodes,
        ),
        (
            "root-not-sent",
            ContextNodeKind::NotSentRoot,
            ContextInclusion::NotSent,
            None,
            "Not sent",
            not_sent_state_nodes(&input),
        ),
    ];
    let mut nodes = Vec::new();
    for (id, kind, inclusion, role, label, children) in roots {
        if children.is_empty() {
            continue;
        }
        nodes.push(aggregate_context_node(
            ContextNodeId::raw(id),
            kind,
            inclusion,
            role,
            label,
            input.row_metadata,
            children,
        ));
    }
    annotate_summary_sources(&mut nodes, input.summary_source_counts);

    nodes
}

/// Running per-role counters that number the chat rows ("User message 3").
#[derive(Default)]
struct MessageCounters {
    user: usize,
    assistant: usize,
    summary: usize,
}

/// The ledger row kind + label for one non-pending message.
fn classify_message(
    message: &ChatCompletionRequestMessage,
    role: ContextRole,
    index: usize,
    text: &str,
    next_tool_result_index: usize,
    counters: &mut MessageCounters,
) -> (ContextNodeKind, String) {
    match role {
        ContextRole::System if index == 0 => {
            (ContextNodeKind::Persona, "System prompt".to_string())
        }
        ContextRole::System => classify_system_note(message, text, counters),
        ContextRole::User => classify_user_message(message, text, counters),
        ContextRole::Assistant => {
            counters.assistant = counters.assistant.saturating_add(1);
            (
                ContextNodeKind::ChatMessage,
                format!("Assistant message {}", counters.assistant),
            )
        }
        ContextRole::Tool => (
            ContextNodeKind::ToolResult,
            tool_result_label(message, next_tool_result_index),
        ),
        ContextRole::ToolSchema => (
            ContextNodeKind::ToolSchema,
            format!("Tool schema {}", index + 1),
        ),
    }
}

/// System messages after the first: instructions discovered on the way, notes
/// from bonsai, or the summary a compaction left behind.
fn classify_system_note(
    message: &ChatCompletionRequestMessage,
    text: &str,
    counters: &mut MessageCounters,
) -> (ContextNodeKind, String) {
    if crate::agent::is_scoped_steering_message(message) {
        return (
            ContextNodeKind::SteeringFile,
            "Instructions for a subfolder".to_string(),
        );
    }
    if crate::agent::is_execution_policy_message(message) {
        return (ContextNodeKind::HarnessNote, "Execution policy".to_string());
    }
    if matches!(message, ChatCompletionRequestMessage::System(system) if system.name.is_some()) {
        let label = if is_background_context_text(text) {
            background_context_label(text)
        } else {
            "Note from bonsai".to_string()
        };
        return (ContextNodeKind::HarnessNote, label);
    }
    counters.summary = counters.summary.saturating_add(1);
    (
        ContextNodeKind::Summary,
        format!("System summary {}", counters.summary),
    )
}

/// User-role messages are often not the user's: the wire name says who wrote
/// them.
fn classify_user_message(
    message: &ChatCompletionRequestMessage,
    text: &str,
    counters: &mut MessageCounters,
) -> (ContextNodeKind, String) {
    use crate::agent::MessageProvenance as From;

    let name = match message {
        ChatCompletionRequestMessage::User(user) => user.name.as_deref(),
        _ => None,
    };
    let written_by = |from: From| name.is_some() && name == from.wire_name();
    if written_by(From::ProjectState) {
        return (
            ContextNodeKind::VolatileState,
            "Project state update".to_string(),
        );
    }
    if is_background_context_text(text) {
        return (ContextNodeKind::Background, background_context_label(text));
    }
    if text.contains(crate::agent::EPISODE_MARKER_PREFIX) && written_by(From::Harness) {
        return (ContextNodeKind::Summary, "Finished task".to_string());
    }
    let note = [
        (
            From::Memory,
            ContextNodeKind::RecalledMemory,
            "Recalled memory",
        ),
        (
            From::ToolImage,
            ContextNodeKind::ToolImage,
            "Image from a tool",
        ),
        (
            From::Peer,
            ContextNodeKind::HarnessNote,
            "Message from another session",
        ),
        (
            From::Harness,
            ContextNodeKind::HarnessNote,
            "Note from bonsai",
        ),
    ]
    .into_iter()
    .find(|(from, _, _)| written_by(*from));
    if let Some((_, kind, label)) = note {
        return (kind, label.to_string());
    }
    counters.user = counters.user.saturating_add(1);
    (
        ContextNodeKind::ChatMessage,
        format!("User message {}", counters.user),
    )
}

struct LedgerMessage<'a> {
    id: &'a ContextNodeId,
    message: &'a ChatCompletionRequestMessage,
    role: ContextRole,
    kind: ContextNodeKind,
    index: usize,
    text: &'a str,
    inclusion: ContextInclusion,
    message_source: &'a ContextSourceRef,
}

/// Child rows for one ledger message, dispatched by role/kind: the system
/// prompt splits into persona + project context, user messages into text and
/// attachments, assistant messages into text and reasoning.
fn message_children(
    input: &ContextLedgerBuildInput<'_>,
    row: LedgerMessage<'_>,
) -> Vec<ContextNode> {
    let LedgerMessage {
        id,
        message,
        role,
        kind,
        index,
        text,
        inclusion,
        message_source,
    } = row;
    let make_ctx = |inclusion, source| NodeBuildContext {
        row_metadata: input.row_metadata,
        estimator: input.prompt_estimator,
        inclusion,
        source,
    };
    match (role, kind) {
        (ContextRole::System, ContextNodeKind::Persona) if index == 0 => {
            let ctx = make_ctx(ContextInclusion::Included, message_source.clone());
            system_context_children(
                id.as_str(),
                text,
                input.persona,
                input.project_context,
                &ctx,
            )
        }
        (ContextRole::User, ContextNodeKind::Background) => {
            let ctx = make_ctx(inclusion, message_source.clone());
            background_message_children(id.as_str(), text, &ctx)
        }
        (ContextRole::User, _) => {
            let ctx = make_ctx(inclusion, message_source.clone());
            user_message_children(
                id.as_str(),
                message,
                text,
                input
                    .mention_read_evidence
                    .get(id.as_str())
                    .map(Vec::as_slice),
                &ctx,
            )
        }
        (ContextRole::Assistant, _) => {
            let ctx = make_ctx(inclusion, message_source.clone());
            assistant_message_children(id.as_str(), message, &ctx)
        }
        _ => Vec::new(),
    }
}

/// The "Not sent" leaves: session state that exists but is not part of the
/// prompt (plan canvas, todo list, memory index). One table row per state
/// kind; blank state contributes no leaf.
fn not_sent_state_nodes(input: &ContextLedgerBuildInput<'_>) -> Vec<ContextNode> {
    let candidates = [
        (
            "not-sent-plan",
            ContextNodeKind::PlanState,
            "Plan canvas",
            input.preview.plan_markdown.as_deref(),
            ContextSourceRef::new(ContextSourceKind::PlanState, "plan-canvas", "plan canvas"),
        ),
        (
            "not-sent-todo",
            ContextNodeKind::TodoState,
            "Todo list",
            input.preview.todo_markdown.as_deref(),
            ContextSourceRef::new(ContextSourceKind::TodoState, "todo-state", "todo state"),
        ),
        (
            "not-sent-memory-index",
            ContextNodeKind::MemoryIndex,
            "Memory index",
            input
                .project_context
                .map(|context| context.memory_index.as_str()),
            ContextSourceRef::new(
                ContextSourceKind::ProjectContext,
                "memory-index",
                "persistent memory index",
            ),
        ),
    ];
    candidates
        .into_iter()
        .filter_map(|(id, kind, label, text, source)| {
            let text = text.map(str::trim).filter(|text| !text.is_empty())?;
            Some(not_sent_node(
                ContextNodeId::raw(id),
                kind,
                label,
                text,
                input.row_metadata,
                input.prompt_estimator,
                source,
            ))
        })
        .collect()
}

pub(crate) fn prompt_cache_token_totals(
    messages: &[ChatCompletionRequestMessage],
    message_tokens: &[usize],
    base_message_count: usize,
    persona: &str,
    project_context: Option<&ProjectContextSnapshot>,
    estimator: &PromptEstimator,
    tool_schema_tokens: usize,
) -> (usize, usize) {
    let (system_cache_tokens, volatile_tail_tokens) =
        system_cache_token_totals(messages, persona, project_context, estimator);
    let included_messages = base_message_count
        .min(messages.len())
        .min(message_tokens.len());
    // Skip the first message only when it is the system message that
    // system_cache_token_totals already counted; otherwise (a conversation with
    // no system message) an unconditional skip(1) would drop message[0]'s tokens
    // from both the system and history buckets.
    let system_counted = matches!(
        messages.first(),
        Some(ChatCompletionRequestMessage::System(_))
    );
    let history_tokens = message_tokens
        .iter()
        .take(included_messages)
        .skip(usize::from(system_counted))
        .copied()
        .sum::<usize>();
    (
        system_cache_tokens
            .saturating_add(history_tokens)
            .saturating_add(tool_schema_tokens),
        volatile_tail_tokens,
    )
}

fn system_cache_token_totals(
    messages: &[ChatCompletionRequestMessage],
    persona: &str,
    project_context: Option<&ProjectContextSnapshot>,
    estimator: &PromptEstimator,
) -> (usize, usize) {
    let Some(message) = messages.first() else {
        return (0, 0);
    };
    let (role, system_text) = describe_message_full(message);
    if role != ContextRole::System {
        return (0, 0);
    }

    if !system_text.starts_with(persona) {
        return (estimator.estimate_text_for_report(&system_text), 0);
    }

    let Some(project_text) = system_project_context_text(&system_text, persona) else {
        return (estimator.estimate_text_for_report(persona), 0);
    };
    let Some(context) = project_context else {
        return (estimator.estimate_text_for_report(&system_text), 0);
    };
    let stable_context = context.cacheable_prefix() == project_text
        || context.cacheable_prefix_smol() == project_text;
    if stable_context {
        // IMPORTANT CACHE INVARIANT: volatile state is now an append-only named
        // user message. Count the complete stable system message as reusable and
        // do not teach diagnostics that the old mutable system tail still exists.
        return (estimator.estimate_text_for_report(&system_text), 0);
    }
    if context.render() != project_text {
        return (estimator.estimate_text_for_report(&system_text), 0);
    }

    let cacheable_project = context.cacheable_prefix();
    let volatile_tail = context.volatile_tail();
    let mut cacheable_prefix = persona.to_string();
    if !cacheable_project.trim().is_empty() || !volatile_tail.trim().is_empty() {
        cacheable_prefix.push_str("\n\n# Project context\n\n");
        cacheable_prefix.push_str(&cacheable_project);
    }
    if !volatile_tail.trim().is_empty() {
        cacheable_prefix.push_str("\n\n");
    }

    let volatile_tail_tokens = if volatile_tail.trim().is_empty() {
        0
    } else {
        estimator.estimate_text_for_report(&volatile_tail)
    };

    (
        estimator.estimate_text_for_report(&cacheable_prefix),
        volatile_tail_tokens,
    )
}

fn system_context_children(
    id: &str,
    system_text: &str,
    persona: &str,
    project_context: Option<&ProjectContextSnapshot>,
    ctx: &NodeBuildContext,
) -> Vec<ContextNode> {
    if !system_text.starts_with(persona) {
        return Vec::new();
    }

    let mut children = vec![
        ctx.leaf(
            format!("{id}-persona"),
            ContextNodeKind::Persona,
            Some(ContextRole::System),
            "Persona",
            ctx.estimator.estimate_text_for_report(persona),
            persona,
        )
        .with_sources([ContextSourceRef::new(
            ContextSourceKind::SystemPrompt,
            "persona",
            "runtime persona",
        )]),
    ];
    let Some(project_text) = system_project_context_text(system_text, persona) else {
        return children;
    };

    // The generic "Project context" leaf is emitted verbatim from two mutually
    // exclusive branches below (no snapshot, and SMOL/legacy layouts). Build it
    // once here so the two paths cannot drift apart.
    let project_context_leaf = || {
        ctx.leaf(
            format!("{id}-project"),
            ContextNodeKind::ProjectEnvironment,
            Some(ContextRole::System),
            "Project context",
            ctx.estimator.estimate_text_for_report(project_text),
            project_text,
        )
        .with_sources([ContextSourceRef::new(
            ContextSourceKind::ProjectContext,
            format!("{id}-project"),
            "project context from system message",
        )])
    };

    let Some(context) = project_context else {
        children.push(project_context_leaf());
        return children;
    };
    // Modes send different selections of these sections (no skills, capped
    // instructions, …). Itemize only bytes that are really in the prompt.
    if !project_text.starts_with(&context.environment) {
        children.push(project_context_leaf());
        return children;
    }

    let mut project_children = vec![
        ctx.leaf(
            format!("{id}-project-env"),
            ContextNodeKind::ProjectEnvironment,
            Some(ContextRole::System),
            "Environment",
            ctx.estimator.estimate_text_for_report(&context.environment),
            &context.environment,
        )
        .with_sources([ContextSourceRef::new(
            ContextSourceKind::ProjectContext,
            "project-environment",
            "project context snapshot",
        )
        .with_detail("environment")]),
    ];
    if !context.steering_files.is_empty() {
        let instructions =
            "## Project instructions\nFollow these steering files (most specific first):";
        project_children.push(
            ctx.leaf(
                format!("{id}-project-instructions"),
                ContextNodeKind::ProjectInstructions,
                Some(ContextRole::System),
                "Project instructions",
                ctx.estimator.estimate_text_for_report(instructions),
                instructions,
            )
            .with_sources([ContextSourceRef::new(
                ContextSourceKind::ProjectContext,
                "project-instructions",
                "project instructions index",
            )]),
        );
    }
    for (index, steering) in context.steering_files.iter().enumerate() {
        let Some(rendered) = [steering.render(), steering.render_smol()]
            .into_iter()
            .find(|rendered| project_text.contains(rendered.as_str()))
        else {
            continue;
        };
        let truncation = if steering.truncated {
            " (truncated)"
        } else {
            ""
        };
        project_children.push(
            ctx.leaf(
                format!("{id}-steering-{index}"),
                ContextNodeKind::SteeringFile,
                Some(ContextRole::System),
                format!(
                    "{} ({}){}",
                    steering.name,
                    steering.directory.display(),
                    truncation
                ),
                ctx.estimator.estimate_text_for_report(&rendered),
                &rendered,
            )
            .with_sources([ContextSourceRef::new(
                ContextSourceKind::SteeringFile,
                steering
                    .directory
                    .join(&steering.name)
                    .display()
                    .to_string(),
                steering.name.clone(),
            )
            .with_detail(steering.directory.display().to_string())]),
        );
    }
    for (slug, kind, label, sections) in [
        (
            "skills",
            ContextNodeKind::SkillsIndex,
            "Skills",
            [&context.skills_index, &context.smol_skills_index],
        ),
        (
            "subagents",
            ContextNodeKind::SubagentsIndex,
            "Subagents",
            [&context.agents_index; 2],
        ),
        (
            "repo-map",
            ContextNodeKind::RepoMap,
            "Repository map",
            [&context.repo_map; 2],
        ),
    ] {
        let sent = sections
            .into_iter()
            .find(|text| !text.trim().is_empty() && project_text.contains(text.as_str()));
        if let Some(text) = sent {
            project_children.push(index_section_node(
                &format!("{id}-{slug}"),
                kind,
                label,
                text,
                ctx,
            ));
        }
    }
    let volatile = context.volatile_tail();
    if !volatile.is_empty() && project_text.ends_with(&volatile) {
        project_children.push(
            ctx.leaf(
                format!("{id}-project-volatile"),
                ContextNodeKind::VolatileState,
                Some(ContextRole::System),
                "Volatile state",
                ctx.estimator.estimate_text_for_report(&volatile),
                &volatile,
            )
            .with_sources([ContextSourceRef::new(
                ContextSourceKind::ProjectContext,
                "volatile-state",
                "volatile project state",
            )]),
        );
    }
    let rendered = project_text;
    let project_sources = child_sources(&project_children);
    children.push(
        ContextNode::parent(
            format!("{id}-project"),
            NodeClassification {
                kind: ContextNodeKind::ProjectEnvironment,
                inclusion: ctx.inclusion,
                role: Some(ContextRole::System),
            },
            "Project context",
            ctx.estimator.estimate_text_for_report(rendered),
            rendered,
            ctx.row_metadata,
            project_children,
        )
        .with_sources(project_sources),
    );
    children
}

/// One prompt section that lists what is available, with a row per entry
/// when it is a `- name — description` list.
fn index_section_node(
    id: &str,
    kind: ContextNodeKind,
    label: &'static str,
    text: &str,
    ctx: &NodeBuildContext,
) -> ContextNode {
    let listed = kind != ContextNodeKind::RepoMap;
    let entries = text
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let entry = line.strip_prefix("- ").filter(|_| listed)?;
            let name = entry.split(" — ").next().unwrap_or(entry);
            Some(ctx.leaf(
                format!("{id}-{index}"),
                kind,
                Some(ContextRole::System),
                name,
                ctx.estimator.estimate_text_for_report(line),
                entry,
            ))
        })
        .collect();
    ContextNode::parent(
        id,
        NodeClassification {
            kind,
            inclusion: ctx.inclusion,
            role: Some(ContextRole::System),
        },
        label,
        ctx.estimator.estimate_text_for_report(text),
        text,
        ctx.row_metadata,
        entries,
    )
    .with_source(ContextSourceRef::new(
        ContextSourceKind::ProjectContext,
        id,
        "project context snapshot",
    ))
}

fn tool_schema_node(
    tools: &[ChatCompletionTool],
    estimate: &PromptEstimate,
    row_metadata: ContextTokenMetadata,
    estimator: &PromptEstimator,
) -> ContextNode {
    let text = serde_json::to_string_pretty(tools).unwrap_or_else(|_err| "[]".to_string());
    let children: Vec<_> = tools
        .iter()
        .enumerate()
        .map(|(index, tool)| {
            let tool_text =
                serde_json::to_string_pretty(tool).unwrap_or_else(|_err| "{}".to_string());
            ContextNode::leaf(
                format!("tool-schema-{index}"),
                NodeClassification {
                    kind: ContextNodeKind::ToolSchema,
                    inclusion: ContextInclusion::Included,
                    role: Some(ContextRole::ToolSchema),
                },
                tool_schema_label(tool, index),
                estimator.estimate_text_for_report(&tool_text),
                &tool_text,
                row_metadata,
            )
            .with_source(ContextSourceRef::new(
                ContextSourceKind::ToolSchema,
                format!("tool-schema-{index}"),
                tool_schema_label(tool, index),
            ))
        })
        .collect();
    let sources = child_sources(&children);
    ContextNode::parent(
        "tool-schemas",
        NodeClassification {
            kind: ContextNodeKind::ToolSchema,
            inclusion: ContextInclusion::Included,
            role: Some(ContextRole::ToolSchema),
        },
        format!("{} active tool definitions", tools.len()),
        estimate.tool_schema_tokens,
        &text,
        row_metadata,
        children,
    )
    .with_sources(sources)
}

fn not_sent_node(
    id: ContextNodeId,
    kind: ContextNodeKind,
    label: &'static str,
    text: &str,
    row_metadata: ContextTokenMetadata,
    estimator: &PromptEstimator,
    source: ContextSourceRef,
) -> ContextNode {
    ContextNode::leaf(
        id,
        NodeClassification {
            kind,
            inclusion: ContextInclusion::NotSent,
            role: None,
        },
        label,
        estimator.estimate_text_for_report(text),
        text,
        row_metadata,
    )
    .with_source(source)
}

pub(crate) fn describe_message_full(
    message: &ChatCompletionRequestMessage,
) -> (ContextRole, String) {
    use serde_json::Value;

    let value = serde_json::to_value(message).unwrap_or(Value::Null);
    let role = role_from_message_value(&value);
    let mut text = message_content_text(&value);
    if let Some(tool_calls) = value.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            let args = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("→ {name}({args})"));
        }
    }
    (role, text.trim().to_string())
}

fn role_from_message_value(value: &serde_json::Value) -> ContextRole {
    match value.get("role").and_then(serde_json::Value::as_str) {
        Some("user") => ContextRole::User,
        Some("assistant") => ContextRole::Assistant,
        Some("tool") => ContextRole::Tool,
        _ => ContextRole::System,
    }
}

pub(crate) fn message_content_text(value: &serde_json::Value) -> String {
    use serde_json::Value;

    match value.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub(crate) fn tool_result_label(message: &ChatCompletionRequestMessage, fallback: usize) -> String {
    let value = serde_json::to_value(message).unwrap_or(serde_json::Value::Null);
    value
        .get("tool_call_id")
        .and_then(serde_json::Value::as_str)
        .map(|id| format!("Tool result {id}"))
        .unwrap_or_else(|| format!("Tool result {fallback}"))
}

pub(crate) fn user_message_children(
    id: &str,
    message: &ChatCompletionRequestMessage,
    text: &str,
    mention_read_evidence: Option<&[ReadEvidence]>,
    ctx: &NodeBuildContext,
) -> Vec<ContextNode> {
    let value = serde_json::to_value(message).unwrap_or(serde_json::Value::Null);
    if let Some(parts) = value.get("content").and_then(serde_json::Value::as_array) {
        return user_content_part_children(id, parts, mention_read_evidence, ctx);
    }

    const MENTION_MARKER: &str = "# @-mention context";
    let Some(marker_start) = text.find(MENTION_MARKER) else {
        return (!text.trim().is_empty())
            .then(|| {
                ctx.leaf(
                    format!("{id}-text"),
                    ContextNodeKind::ChatMessage,
                    Some(ContextRole::User),
                    "Message text",
                    ctx.estimator.estimate_text_for_report(text),
                    text,
                )
            })
            .into_iter()
            .collect();
    };
    let body = text[..marker_start].trim_end();
    let mention_block = text[marker_start + MENTION_MARKER.len()..].trim_start();

    let mut children = Vec::new();
    if !body.trim().is_empty() {
        children.push(ctx.leaf(
            format!("{id}-text"),
            ContextNodeKind::ChatMessage,
            Some(ContextRole::User),
            "Message text",
            ctx.estimator.estimate_text_for_report(body),
            body,
        ));
    }

    let mention_evidence = mention_read_evidence.unwrap_or_default();
    let mut used_evidence = HashSet::new();
    for (index, section) in mention_sections(mention_block).into_iter().enumerate() {
        let label = section
            .lines()
            .next()
            .map(|line| line.trim_start_matches('#').trim().to_string())
            .filter(|line| !line.is_empty())
            .unwrap_or_else(|| format!("@-mention {}", index + 1));
        children.push(
            ctx.leaf(
                format!("{id}-mention-{index}"),
                ContextNodeKind::Mention,
                Some(ContextRole::User),
                label.clone(),
                ctx.estimator.estimate_text_for_report(&section),
                &section,
            )
            .with_sources([ContextSourceRef::new(
                ContextSourceKind::ContextMessage,
                format!("{id}-mention-{index}"),
                "expanded @-mention",
            )
            .with_detail(label.clone())]),
        );
        if let Some(evidence) =
            mention_section_read_evidence(&section, mention_evidence, &mut used_evidence)
        {
            children.push(read_freshness_node(
                &format!("{id}-mention-{index}"),
                Some(ContextRole::User),
                ContextSourceRef::new(
                    ContextSourceKind::ContextMessage,
                    format!("{id}-mention-{index}"),
                    "@-mention freshness",
                )
                .with_detail(evidence.observation().display_path().to_string()),
                evidence,
                ctx,
            ));
        }
    }
    children
}

fn mention_section_read_evidence<'a>(
    section: &str,
    evidence: &'a [ReadEvidence],
    used_indices: &mut HashSet<usize>,
) -> Option<&'a ReadEvidence> {
    let display_path = section.lines().find_map(|line| {
        line.strip_prefix("File: ")
            .map(|rest| rest.split_once(" (").map_or(rest, |(path, _rest)| path))
    })?;
    evidence
        .iter()
        .enumerate()
        .find(|(index, candidate)| {
            !used_indices.contains(index) && candidate.observation().display_path() == display_path
        })
        .map(|(index, evidence)| {
            used_indices.insert(index);
            evidence
        })
}

fn user_content_part_children(
    id: &str,
    parts: &[serde_json::Value],
    mention_read_evidence: Option<&[ReadEvidence]>,
    ctx: &NodeBuildContext,
) -> Vec<ContextNode> {
    let mut children = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if let Some(text) = part.get("text").and_then(serde_json::Value::as_str) {
            if text.trim().is_empty() {
                continue;
            }
            children.push(ctx.leaf(
                format!("{id}-text-part-{index}"),
                ContextNodeKind::ChatMessage,
                Some(ContextRole::User),
                if children.is_empty() {
                    "Message text".to_string()
                } else {
                    format!("Text part {}", index + 1)
                },
                ctx.estimator.estimate_text_for_report(text),
                text,
            ));
            continue;
        }

        if let Some(image_url) = part
            .get("image_url")
            .and_then(|value| value.get("url"))
            .and_then(serde_json::Value::as_str)
        {
            let detail = part
                .get("image_url")
                .and_then(|value| value.get("detail"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("auto");
            // Count an inline image the way the prompt estimator does: as a
            // placeholder, not its base64 payload. Tokenizing a megabyte data
            // URL overstates the cost and stalls every report built mid-run.
            let shown = if image_url.starts_with("data:") {
                "[image]"
            } else {
                image_url
            };
            let text = format!(
                "image_url bytes: {}\ndetail: {}\n{}",
                image_url.len(),
                detail,
                shown
            );
            children.push(
                ctx.leaf(
                    format!("{id}-image-part-{index}"),
                    ContextNodeKind::Attachment,
                    Some(ContextRole::User),
                    format!("Image attachment {}", index + 1),
                    ctx.estimator.estimate_text_for_report(&text),
                    &text,
                )
                .with_sources([ContextSourceRef::new(
                    ContextSourceKind::ContextMessage,
                    format!("{id}-image-part-{index}"),
                    "user attachment",
                )
                .with_detail("image_url")]),
            );
            continue;
        }

        let text = serde_json::to_string_pretty(part).unwrap_or_else(|_err| "{}".to_string());
        children.push(
            ctx.leaf(
                format!("{id}-attachment-{index}"),
                ContextNodeKind::Attachment,
                Some(ContextRole::User),
                format!("Attachment {}", index + 1),
                ctx.estimator.estimate_text_for_report(&text),
                &text,
            )
            .with_sources([ContextSourceRef::new(
                ContextSourceKind::ContextMessage,
                format!("{id}-attachment-{index}"),
                "user attachment",
            )]),
        );
    }
    if let Some(mention_read_evidence) = mention_read_evidence {
        for (index, evidence) in mention_read_evidence.iter().enumerate() {
            children.push(read_freshness_node(
                &format!("{id}-mention-{index}"),
                Some(ContextRole::User),
                ContextSourceRef::new(
                    ContextSourceKind::ContextMessage,
                    format!("{id}-mention-{index}"),
                    "@-mention freshness",
                )
                .with_detail(evidence.observation().display_path().to_string()),
                evidence,
                ctx,
            ));
        }
    }
    children
}

pub(crate) fn background_message_children(
    id: &str,
    text: &str,
    ctx: &NodeBuildContext,
) -> Vec<ContextNode> {
    let kind = if is_background_status_text(text) {
        ContextNodeKind::TaskStatus
    } else {
        ContextNodeKind::OutputText
    };
    let label = if kind == ContextNodeKind::TaskStatus {
        "Background task status"
    } else {
        "Background task output"
    };
    vec![
        ctx.leaf(
            format!("{id}-background"),
            kind,
            Some(ContextRole::User),
            label,
            ctx.estimator.estimate_text_for_report(text),
            text,
        )
        .with_sources([ContextSourceRef::new(
            ContextSourceKind::BackgroundTask,
            id,
            label,
        )]),
    ]
}

fn mention_sections(block: &str) -> Vec<String> {
    let mut sections = Vec::new();
    let mut current = String::new();
    for line in block.lines() {
        if line.starts_with("## ") && !current.trim().is_empty() {
            sections.push(current.trim_end().to_string());
            current.clear();
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        sections.push(current.trim_end().to_string());
    }
    sections
}

pub(crate) fn assistant_message_children(
    id: &str,
    message: &ChatCompletionRequestMessage,
    ctx: &NodeBuildContext,
) -> Vec<ContextNode> {
    let value = serde_json::to_value(message).unwrap_or(serde_json::Value::Null);
    let content = message_content_text(&value);
    let mut children = Vec::new();
    if !content.trim().is_empty() {
        children.push(ctx.leaf(
            format!("{id}-content"),
            ContextNodeKind::ChatMessage,
            Some(ContextRole::Assistant),
            "Assistant content",
            ctx.estimator.estimate_text_for_report(&content),
            &content,
        ));
    }
    children
}

pub(crate) fn tool_schema_label(
    tool: &async_openai::types::chat::ChatCompletionTool,
    fallback: usize,
) -> String {
    let value = serde_json::to_value(tool).unwrap_or(serde_json::Value::Null);
    value
        .pointer("/function/name")
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("tool {}", fallback + 1))
}

pub(crate) fn aggregate_context_node(
    id: impl Into<ContextNodeId>,
    kind: ContextNodeKind,
    inclusion: ContextInclusion,
    role: Option<ContextRole>,
    label: impl Into<String>,
    token_metadata: ContextTokenMetadata,
    children: Vec<ContextNode>,
) -> ContextNode {
    // A row the user left out keeps its size, but the group must not claim it.
    let tokens = children
        .iter()
        .map(|child| {
            if inclusion.counts_toward_prompt() {
                child.counted_tokens()
            } else {
                child.tokens
            }
        })
        .sum();
    let chars = children.iter().map(|child| child.chars).sum();
    let bytes = children.iter().map(|child| child.bytes).sum();
    let sources = child_sources(&children);
    ContextNode {
        id: id.into(),
        kind,
        inclusion,
        role,
        label: label.into(),
        tokens,
        chars,
        bytes,
        source: token_metadata.source,
        confidence: token_metadata.confidence,
        preview: String::new(),
        sources,
        children,
    }
}

pub(crate) fn message_node_with_framing(mut node: ContextNode) -> ContextNode {
    if node.children.is_empty() || !node.inclusion.counts_toward_prompt() {
        return node;
    }
    let child_tokens = node
        .children
        .iter()
        .filter(|child| child.inclusion.counts_toward_prompt())
        .map(|child| child.tokens)
        .sum::<usize>();
    if node.tokens <= child_tokens {
        return node;
    }
    let delta = node.tokens - child_tokens;
    node.children.push(
        ContextNode::leaf(
            node.id.child("framing"),
            NodeClassification {
                kind: ContextNodeKind::FramingAdjustment,
                inclusion: ContextInclusion::Adjustment,
                role: node.role,
            },
            "Message framing",
            delta,
            "Provider message framing and tokenizer overhead for this row.",
            ContextTokenMetadata {
                source: node.source,
                confidence: node.confidence,
            },
        )
        .with_source(ContextSourceRef::new(
            ContextSourceKind::Framing,
            node.id.child("framing").into_string(),
            "provider framing",
        )),
    );
    node
}

#[derive(Debug)]
pub(crate) struct AssistantToolCallContext {
    pub(crate) call_id: String,
    pub(crate) name: String,
    pub(crate) arguments: String,
}

pub(crate) fn assistant_tool_calls(
    message: &ChatCompletionRequestMessage,
) -> Option<Vec<AssistantToolCallContext>> {
    use async_openai::types::chat::ChatCompletionMessageToolCalls;

    let ChatCompletionRequestMessage::Assistant(assistant) = message else {
        return None;
    };
    let calls = assistant.tool_calls.as_ref()?;
    let parsed = calls
        .iter()
        .map(|call| match call {
            ChatCompletionMessageToolCalls::Function(call) => AssistantToolCallContext {
                call_id: call.id.clone(),
                name: call.function.name.clone(),
                arguments: call.function.arguments.clone(),
            },
            // Keep the generic label for custom calls outside the function schema.
            ChatCompletionMessageToolCalls::Custom(call) => AssistantToolCallContext {
                call_id: call.id.clone(),
                name: "tool".to_string(),
                arguments: String::new(),
            },
        })
        .collect::<Vec<_>>();
    (!parsed.is_empty()).then_some(parsed)
}

pub(crate) fn tool_message_call_id(message: &ChatCompletionRequestMessage) -> Option<String> {
    match message {
        ChatCompletionRequestMessage::Tool(tool) => Some(tool.tool_call_id.clone()),
        _ => None,
    }
}

pub(crate) fn message_control_ids(
    index: usize,
    message: &ChatCompletionRequestMessage,
    message_id: Option<&str>,
) -> Vec<String> {
    let mut ids = vec![
        message_id
            .map(ToString::to_string)
            .unwrap_or_else(|| ContextNodeId::message(index).into_string()),
    ];
    if let Some(calls) = assistant_tool_calls(message) {
        ids.extend(
            calls
                .into_iter()
                .map(|call| ContextNodeId::tool(&call.call_id).into_string()),
        );
    }
    if let Some(call_id) = tool_message_call_id(message) {
        ids.push(ContextNodeId::tool(&call_id).into_string());
    }
    ids
}

/// Builds the `/ctx` leaves under one tool call. Owns the shared id prefix,
/// call id, estimator, and row metadata so each leaf reads as one call. Every
/// leaf id derives from `id` — the call's own node id, which embeds the call
/// id — so no post-hoc id fixup is needed.
struct ToolLeafBuilder<'a> {
    id: &'a str,
    call_id: &'a str,
    row_metadata: ContextTokenMetadata,
    estimator: &'a PromptEstimator,
}

impl ToolLeafBuilder<'_> {
    /// A leaf sourced from the tool result: `{id}-{suffix}`, with
    /// `source_detail` naming which part of the result it shows.
    fn result_leaf(
        &self,
        suffix: &str,
        kind: ContextNodeKind,
        label: impl Into<String>,
        text: &str,
        source_detail: &'static str,
    ) -> ContextNode {
        self.leaf_with_source(
            suffix,
            kind,
            label,
            text,
            ContextSourceRef::new(ContextSourceKind::ToolResult, self.call_id, source_detail),
        )
    }

    fn leaf_with_source(
        &self,
        suffix: &str,
        kind: ContextNodeKind,
        label: impl Into<String>,
        text: &str,
        source: ContextSourceRef,
    ) -> ContextNode {
        ContextNode::leaf(
            format!("{}-{suffix}", self.id),
            NodeClassification {
                kind,
                inclusion: ContextInclusion::Included,
                role: Some(ContextRole::Tool),
            },
            label,
            self.estimator.estimate_text_for_report(text),
            text,
            self.row_metadata,
        )
        .with_source(source)
    }

    /// The "Model-visible output" leaf — the text the model actually received
    /// — carrying both the message source and the tool-result source.
    fn model_visible_output(&self, text: &str, message_source: ContextSourceRef) -> ContextNode {
        ContextNode::leaf(
            format!("{}-output", self.id),
            NodeClassification {
                kind: ContextNodeKind::OutputText,
                inclusion: ContextInclusion::Included,
                role: Some(ContextRole::Tool),
            },
            "Model-visible output",
            self.estimator.estimate_text_for_report(text),
            text,
            self.row_metadata,
        )
        .with_sources([
            message_source,
            ContextSourceRef::new(ContextSourceKind::ToolResult, self.call_id, "tool result"),
        ])
    }
}

fn tool_result_children(
    id: &str,
    call_id: &str,
    output_text: &str,
    detail: Option<&ToolContextDetail>,
    row_metadata: ContextTokenMetadata,
    estimator: &PromptEstimator,
    source: ContextSourceRef,
) -> Vec<ContextNode> {
    let leaves = ToolLeafBuilder {
        id,
        call_id,
        row_metadata,
        estimator,
    };
    let Some(detail) = detail else {
        return vec![leaves.model_visible_output(output_text, source)];
    };

    match &detail.result {
        ToolContextResult::Text { rendered } => {
            let ctx = NodeBuildContext {
                row_metadata,
                estimator,
                inclusion: ContextInclusion::Included,
                source: source.clone(),
            };
            let mut children = vec![leaves.model_visible_output(rendered, source)];
            if let Some(evidence) = &detail.read_evidence {
                children.push(read_freshness_node(
                    id,
                    Some(ContextRole::Tool),
                    ContextSourceRef::new(ContextSourceKind::ToolResult, call_id, "read freshness"),
                    evidence,
                    &ctx,
                ));
            }
            children
        }
        ToolContextResult::Command {
            rendered,
            stdout,
            stderr,
            exit_code,
            timed_out,
            truncation,
        } => {
            let status_text = command_status_text(*exit_code, *timed_out);
            let mut children = vec![
                leaves.model_visible_output(rendered, source.clone()),
                leaves.result_leaf(
                    "status",
                    ContextNodeKind::TaskStatus,
                    "Command status",
                    &status_text,
                    "tool execution status",
                ),
            ];
            if !stdout.is_empty() {
                children.push(leaves.result_leaf(
                    "stdout",
                    ContextNodeKind::Stdout,
                    "stdout",
                    stdout,
                    "tool stdout",
                ));
            }
            if !stderr.is_empty() {
                children.push(leaves.result_leaf(
                    "stderr",
                    ContextNodeKind::Stderr,
                    "stderr",
                    stderr,
                    "tool stderr",
                ));
            }
            if let Some(truncation) = truncation {
                let text = format!(
                    "Full output saved to: {}\n{} chars total; {} chars included in the model-visible preview.",
                    truncation.path, truncation.total_chars, truncation.preview_chars
                );
                children.push(leaves.result_leaf(
                    "truncation",
                    ContextNodeKind::TruncationFile,
                    "Truncation file",
                    &text,
                    "truncated tool output",
                ));
            }
            children
        }
        ToolContextResult::BackgroundTaskStarted { task_id, message } => vec![
            // Sourced from the background task itself, not the tool result.
            leaves.leaf_with_source(
                "status",
                ContextNodeKind::TaskStatus,
                format!("Background task {task_id}"),
                message,
                ContextSourceRef::new(
                    ContextSourceKind::BackgroundTask,
                    task_id,
                    "background task",
                ),
            ),
            leaves.model_visible_output(message, source),
        ],
        ToolContextResult::SubagentStarted {
            subtask_id,
            message,
        } => vec![
            leaves.leaf_with_source(
                "status",
                ContextNodeKind::TaskStatus,
                format!("Background subagent {subtask_id}"),
                message,
                ContextSourceRef::new(
                    ContextSourceKind::BackgroundTask,
                    subtask_id,
                    "background subagent",
                ),
            ),
            leaves.model_visible_output(message, source),
        ],
        ToolContextResult::Edit {
            summary,
            diff_preview,
        } => vec![
            leaves.model_visible_output(summary, source),
            leaves.result_leaf(
                "diff",
                ContextNodeKind::Diff,
                "Diff",
                diff_preview,
                "tool diff",
            ),
        ],
        ToolContextResult::Image { description, image } => {
            let image_text = format!(
                "mime_type: {}\nbase64 bytes: {}",
                image.mime_type, image.base64_bytes
            );
            vec![
                leaves.model_visible_output(description, source),
                leaves.result_leaf(
                    "image",
                    ContextNodeKind::Image,
                    "Image metadata",
                    &image_text,
                    "tool image metadata",
                ),
            ]
        }
    }
}

fn read_freshness_node(
    id: &str,
    role: Option<ContextRole>,
    source: ContextSourceRef,
    evidence: &ReadEvidence,
    ctx: &NodeBuildContext,
) -> ContextNode {
    let text = evidence.ledger_text();
    ContextNode::leaf(
        format!("{id}-read-freshness"),
        NodeClassification {
            kind: ContextNodeKind::ReadFreshness,
            inclusion: ContextInclusion::NotSent,
            role,
        },
        format!("Read {}", evidence.ledger_label()),
        0,
        &text,
        ctx.row_metadata,
    )
    .with_source(source)
}

pub(crate) fn command_status_text(exit_code: Option<i32>, timed_out: bool) -> String {
    if timed_out {
        "timed out: true".to_string()
    } else {
        match exit_code {
            Some(code) => format!("exit code: {code}\ntimed out: false"),
            None => "exit code: unknown\ntimed out: false".to_string(),
        }
    }
}
