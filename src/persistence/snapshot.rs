//! Captured engine state and the data supplied to one atomic snapshot.
use crate::agent::{Agent, ContextControlState, ContextMessageSnapshot, UsageTotals, UsageTurn};
use crate::context_view::CompactionEvent;
use crate::protocol::TranscriptItem;
use crate::todo::TodoItem;
use crate::tool::read_evidence::{InspectionEventRecord, ReadEvidenceRecord};
use async_openai::types::chat::ChatCompletionRequestMessage;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(crate) struct AgentStateSnapshot {
    pub(super) context: ContextMessageSnapshot,
    pub(super) tool_call_identities: Vec<crate::provider::ToolCallIdentity>,
    pub(super) native_replay: crate::agent::NativeReplaySnapshot,
    pub(super) read_evidence: Vec<ReadEvidenceRecord>,
    pub(super) inspection_events: Vec<InspectionEventRecord>,
    pub(super) usage: UsageTotals,
    pub(super) controls: HashMap<String, ContextControlState>,
    pub(super) sources: HashMap<String, Vec<ChatCompletionRequestMessage>>,
    pub(super) source_stable_ids: HashMap<String, Vec<String>>,
    pub(super) compaction_events: Vec<CompactionEvent>,
    pub(super) usage_turns: Arc<Vec<UsageTurn>>,
    pub(super) verification_runs: Vec<crate::verification::VerificationRunRecord>,
    pub(super) self_review_runs: Vec<crate::self_review::SelfReviewRunRecord>,
    /// `None` when the episodes feature is unwired — persistence then never
    /// touches the episode tables, not even with a bare DELETE.
    pub(super) episodes: Option<Vec<crate::episode::Episode>>,
    pub(super) peer_delivery_receipts: Vec<crate::storage::PeerDeliveryReceipt>,
    /// Folders outside the project the session may read.
    pub(super) read_folders: Vec<std::path::PathBuf>,
}

impl AgentStateSnapshot {
    pub(crate) fn capture(agent: &Agent) -> Self {
        Self {
            context: agent.context_message_snapshot(),
            tool_call_identities: agent.tool_call_identity_snapshot(),
            native_replay: agent.native_replay_snapshot(),
            read_evidence: agent.read_evidence_snapshot(),
            inspection_events: agent.inspection_event_snapshot(),
            usage: agent.usage_totals(),
            controls: agent.context_controls().clone(),
            sources: agent.summary_sources().clone(),
            source_stable_ids: agent.summary_source_stable_ids().clone(),
            compaction_events: agent.compaction_events().to_vec(),
            usage_turns: agent.shared_usage_turns(),
            verification_runs: agent.verification_runs().to_vec(),
            self_review_runs: agent.self_review_runs().to_vec(),
            episodes: agent.episodes_snapshot(),
            peer_delivery_receipts: agent.pending_peer_delivery_receipts(),
            read_folders: agent.read_folders().added(),
        }
    }

    /// Prepare a boundary from the flushed snapshot. The rotation transaction
    /// decides whether the outgoing episode actually closes.
    pub(crate) fn into_rotation_boundary(self) -> Option<crate::episode::Episode> {
        let mut ledger = crate::episode::EpisodeLedger::default();
        ledger.restore(self.episodes?);
        let seq = ledger.close_active(
            crate::episode::EpisodeCloseReason::HardBoundary,
            self.context.ids.last()?.clone(),
            crate::util::time::now_ms(),
        )?;
        ledger
            .into_episodes()
            .into_iter()
            .find(|episode| episode.seq() == seq)
    }

    /// A crash between intent and settlement leaves filesystem effects unknown.
    /// Keep observations for freshness checks, but grant no edit access from
    /// those reads and never carry a passing verdict across the uncertain gap.
    pub(crate) fn mark_effects_uncertain(&mut self) {
        use crate::verification::VerificationRunStatus;
        for read in &mut self.read_evidence {
            read.evidence.invalidate_observation();
        }
        for run in &mut self.verification_runs {
            if matches!(
                run.status,
                VerificationRunStatus::Passed | VerificationRunStatus::Unstable
            ) {
                run.status = VerificationRunStatus::Stale;
                run.observed_final_workspace = None;
            }
        }
    }

    pub(crate) fn set_usage_totals(&mut self, usage: UsageTotals) {
        self.usage = usage;
    }

    pub(crate) fn context_mut(&mut self) -> &mut ContextMessageSnapshot {
        &mut self.context
    }

    pub(crate) fn context(&self) -> &ContextMessageSnapshot {
        &self.context
    }

    pub(crate) fn tool_call_identities(&self) -> &[crate::provider::ToolCallIdentity] {
        &self.tool_call_identities
    }

    pub(crate) fn native_replay(&self) -> &crate::agent::NativeReplaySnapshot {
        &self.native_replay
    }

    pub(crate) fn read_evidence(&self) -> &[ReadEvidenceRecord] {
        &self.read_evidence
    }

    pub(crate) fn inspection_events(&self) -> &[InspectionEventRecord] {
        &self.inspection_events
    }

    pub(crate) fn controls(&self) -> &HashMap<String, ContextControlState> {
        &self.controls
    }

    pub(crate) fn sources(&self) -> &HashMap<String, Vec<ChatCompletionRequestMessage>> {
        &self.sources
    }

    pub(crate) fn source_stable_ids(&self) -> &HashMap<String, Vec<String>> {
        &self.source_stable_ids
    }

    pub(crate) fn compaction_events(&self) -> &[CompactionEvent] {
        &self.compaction_events
    }

    pub(crate) fn usage(&self) -> &UsageTotals {
        &self.usage
    }

    pub(crate) fn usage_turns(&self) -> &[UsageTurn] {
        &self.usage_turns
    }

    pub(crate) fn verification_runs(&self) -> &[crate::verification::VerificationRunRecord] {
        &self.verification_runs
    }

    pub(crate) fn self_review_runs(&self) -> &[crate::self_review::SelfReviewRunRecord] {
        &self.self_review_runs
    }

    pub(crate) fn episodes(&self) -> Option<&[crate::episode::Episode]> {
        self.episodes.as_deref()
    }

    pub(crate) fn read_folders(&self) -> &[std::path::PathBuf] {
        &self.read_folders
    }

    pub(crate) fn peer_delivery_receipts(&self) -> &[crate::storage::PeerDeliveryReceipt] {
        &self.peer_delivery_receipts
    }
}

#[derive(Debug)]
pub(crate) struct UsageStateSnapshot {
    pub(crate) usage: UsageTotals,
    pub(crate) turns: Arc<Vec<UsageTurn>>,
}

#[derive(Debug)]
pub(crate) struct SessionSnapshotData<'a> {
    pub(crate) transcript: &'a [TranscriptItem],
    pub(crate) plan: &'a crate::plan::PlanDoc,
    pub(crate) todos: &'a [TodoItem],
    pub(crate) agent: Option<&'a AgentStateSnapshot>,
    pub(crate) fallback_usage: Option<&'a UsageStateSnapshot>,
    pub(crate) ui_peer_delivery_receipts: &'a [crate::storage::PeerDeliveryReceipt],
    pub(crate) agent_peer_delivery_receipts: &'a [crate::storage::PeerDeliveryReceipt],
}

impl SessionSnapshotData<'_> {
    pub(super) fn meaningful_activity(&self, kind: crate::storage::SessionKind) -> bool {
        self.transcript.iter().any(|item| {
            matches!(
                item,
                TranscriptItem::UserMessage { .. }
                    | TranscriptItem::ReviewMessage { .. }
                    | TranscriptItem::UserImageMessage { .. }
                    | TranscriptItem::ToolActivity(_)
                    | TranscriptItem::ExecutionGroup(_)
            )
        }) || (!self.plan.is_empty() && kind != crate::storage::SessionKind::LegacyUnclassified)
            || self
                .agent
                .is_some_and(|agent| !agent.usage_turns().is_empty())
            || self
                .fallback_usage
                .is_some_and(|usage| !usage.turns.is_empty())
    }

    pub(super) fn latest_diagnostic(&self) -> Option<&str> {
        self.transcript.iter().rev().find_map(|item| match item {
            TranscriptItem::CommandOutput {
                kind: crate::protocol::CommandOutputKind::Error,
                text,
            } => Some(text.as_str()),
            TranscriptItem::Error { error } => Some(error.detail.as_str()),
            _ => None,
        })
    }
}

/// Normalize a title copied from existing plan content.
pub(crate) fn derive_session_title(input: &str) -> Option<String> {
    const MAX_CHARS: usize = 60;
    let collapsed = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= MAX_CHARS {
        return Some(collapsed);
    }
    let truncated: String = collapsed.chars().take(MAX_CHARS).collect();
    let head = match truncated.rfind(' ') {
        Some(idx) if idx >= MAX_CHARS / 2 => &truncated[..idx],
        _ => truncated.trim_end(),
    };
    Some(format!("{}…", head.trim_end()))
}

/// Derive a compact fallback from a human request without another model call.
pub(crate) fn derive_chat_title(input: &str) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;

    // Prefer a complete short request. Don't turn an entire pasted task into
    // a sidebar label, or borrow text from an attachment or the model's reply.
    let text = input
        .split_whitespace()
        .take(96)
        .collect::<Vec<_>>()
        .join(" ");
    let mut subject = text.as_str();
    while let Some(task) = [
        "could you",
        "can you",
        "please",
        "work through this with a todo list",
        "work through this",
    ]
    .iter()
    .find_map(|prefix| {
        let (head, tail) = subject.split_at_checked(prefix.len())?;
        if head.eq_ignore_ascii_case(prefix) && tail.starts_with([' ', ',', ':']) {
            let tail = tail.trim_start_matches([' ', ',', ':']);
            (!tail.is_empty()).then_some(tail)
        } else {
            None
        }
    }) {
        subject = task;
    }
    let words = subject.split_whitespace().collect::<Vec<_>>();
    let task = checklist_subject(&words).join(" ");
    let subject = task
        .split_once(", then ")
        .map_or(task.as_str(), |(task, _)| task);
    let mut words = subject.split_whitespace();
    let mut title = words.by_ref().take(8).collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return None;
    }
    if let Some((limit, _)) = title.char_indices().nth(51) {
        // Keep identifiers intact when possible, and never split an emoji.
        let end = title[..limit]
            .rfind(' ')
            .filter(|i| *i >= limit / 2)
            .unwrap_or_else(|| {
                title
                    .grapheme_indices(true)
                    .take_while(|(i, _)| *i <= limit)
                    .last()
                    .map_or(0, |(i, _)| i)
            });
        title.truncate(end);
    } else if words.next().is_none() {
        return Some(title);
    }
    Some(format!("{}…", title.trim_end_matches([' ', ',', ';'])))
}

// Split only on the next step number. A number inside a task may be a
// reference, a version, or part of the command the user asked us to run.
fn checklist_subject<'a>(words: &'a [&str]) -> &'a [&'a str] {
    let ["1." | "1)", first @ ..] = words else {
        return words;
    };
    if first.is_empty() {
        return words;
    }
    let Some(next) = first
        .iter()
        .position(|word| matches!(*word, "2." | "2)"))
        .filter(|&next| next > 0 && next + 1 < first.len())
    else {
        return first;
    };
    let (first, rest) = first.split_at(next);
    // Keep an initial test run when it's the only task. Otherwise the next
    // item usually says what's being changed.
    if first[0].eq_ignore_ascii_case("run")
        && first
            .iter()
            .any(|word| word.eq_ignore_ascii_case("test") || word.eq_ignore_ascii_case("tests"))
    {
        let second = &rest[1..];
        let end = second
            .iter()
            .position(|word| matches!(*word, "3." | "3)"))
            .filter(|&end| end > 0)
            .unwrap_or(second.len());
        return &second[..end];
    }
    first
}

#[cfg(test)]
mod title_tests {
    use super::derive_chat_title;

    #[test]
    fn derive_chat_title_finds_the_task_behind_a_checklist() {
        for subject in ["fix cart rounding", "repair parser.rs"] {
            let prompt = format!(
                "Please work through this with a todo list: 1) run the whole test suite \
                 2) {subject} 3) rerun the tests"
            );
            assert_eq!(derive_chat_title(&prompt).as_deref(), Some(subject));
        }
    }

    #[test]
    fn derive_chat_title_keeps_identifiers_and_the_only_task() {
        for (request, subject) in [
            (
                "PLEASE,  explain  parse_amount()\n",
                "explain parse_amount()",
            ),
            ("Please fix cart.rs, then verify the change", "fix cart.rs"),
            ("Please can you explain cart.rs?", "explain cart.rs?"),
            ("Could you please explain cart.rs?", "explain cart.rs?"),
            (
                "Work through this with a todo list:\n1) fix issue 23) edge handling\n2) test",
                "fix issue 23) edge handling",
            ),
            ("Work through this:\n1. run the tests", "run the tests"),
            (
                "Work through this: fix résumé parsing",
                "fix résumé parsing",
            ),
            ("Please", "Please"),
            ("PleaseWait() in Rust", "PleaseWait() in Rust"),
            ("版本 2.0 支持", "版本 2.0 支持"),
        ] {
            assert_eq!(
                derive_chat_title(request).as_deref(),
                Some(subject),
                "{request}"
            );
        }
    }

    #[test]
    fn derive_chat_title_bounds_long_words_without_splitting_graphemes() {
        let title = derive_chat_title(&"👩‍💻".repeat(80)).unwrap();
        let body = title.strip_suffix('…').unwrap();
        assert!(title.chars().count() <= 52);
        assert!(body.len() >= "👩‍💻".len());
        assert_eq!(body.replace("👩‍💻", ""), "");
    }
}
