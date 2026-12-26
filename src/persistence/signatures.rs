//! Stable fingerprints for persisted snapshot components.
use super::AgentStateSnapshot;
use crate::agent::{ContextControlState, ContextMessageSnapshot, UsageTotals, UsageTurn};
use crate::context_view::CompactionEvent;
use crate::protocol::{ToolActivity, TranscriptItem};
use crate::todo::TodoItem;
use crate::tool::read_evidence::{InspectionEventRecord, ReadEvidenceRecord};
use async_openai::types::chat::ChatCompletionRequestMessage;
use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct AgentStateSignatures {
    pub(crate) context: u64,
    pub(crate) context_controls: u64,
    pub(crate) usage: u64,
    pub(crate) verification: u64,
    pub(crate) self_review: u64,
    pub(crate) episodes: u64,
    pub(crate) read_folders: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionSnapshotSignatures {
    pub(crate) transcript: u64,
    pub(crate) plan: u64,
    pub(crate) todo: u64,
    pub(crate) context: u64,
    pub(crate) context_controls: u64,
    pub(crate) usage: u64,
    pub(crate) verification: u64,
    pub(crate) self_review: u64,
    pub(crate) episodes: u64,
    pub(crate) read_folders: u64,
}

impl SessionSnapshotSignatures {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn reset_to(
        &mut self,
        transcript: &[TranscriptItem],
        plan: &crate::plan::PlanDoc,
        todos: &[TodoItem],
    ) {
        self.transcript = transcript_signature(transcript);
        self.plan = plan_signature(plan);
        self.todo = todo_signature(todos);
        self.context = 0;
        self.context_controls = 0;
        self.usage = 0;
        self.verification = 0;
        self.self_review = 0;
        self.episodes = 0;
        self.read_folders = 0;
    }
}

pub(crate) fn agent_state_signatures(snapshot: &AgentStateSnapshot) -> AgentStateSignatures {
    AgentStateSignatures {
        context: context_signature(
            &snapshot.context,
            &snapshot.read_evidence,
            &snapshot.inspection_events,
            &snapshot.tool_call_identities,
            &snapshot.native_replay,
        ),
        context_controls: context_control_signature(
            &snapshot.controls,
            &snapshot.sources,
            &snapshot.source_stable_ids,
            &snapshot.compaction_events,
        ),
        usage: usage_signature(snapshot.usage, &snapshot.usage_turns),
        verification: verification_signature(&snapshot.verification_runs),
        self_review: self_review_signature(&snapshot.self_review_runs),
        episodes: episodes_signature(snapshot.episodes.as_deref()),
        read_folders: read_folders_signature(&snapshot.read_folders),
    }
}

fn read_folders_signature(folders: &[std::path::PathBuf]) -> u64 {
    let mut hasher = DefaultHasher::new();
    folders.hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn usage_state_signature(usage: UsageTotals, turns: &[UsageTurn]) -> u64 {
    usage_signature(usage, turns)
}

fn suppressed_transcript_item(item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::AssistantMessage { text }
        | TranscriptItem::ReasoningSummary { text }
        | TranscriptItem::WorkLog { text }
        | TranscriptItem::PeerMessage { text, .. } => text.trim().is_empty(),
        TranscriptItem::CommandOutput {
            kind: crate::protocol::CommandOutputKind::Status,
            text,
        } => {
            text.starts_with("[context] prompt estimate ")
                && text.contains("continuing with heuristic fallback")
        }
        TranscriptItem::ExecutionGroup(group) => group.tools.is_empty(),
        _ => false,
    }
}

pub(crate) fn transcript_signature(transcript: &[TranscriptItem]) -> u64 {
    let mut hasher = DefaultHasher::new();
    transcript
        .iter()
        .filter(|item| !suppressed_transcript_item(item))
        .count()
        .hash(&mut hasher);
    for item in transcript {
        if suppressed_transcript_item(item) {
            continue;
        }
        hash_transcript_item(item, &mut hasher);
    }
    hasher.finish()
}

pub(crate) fn plan_signature(plan: &crate::plan::PlanDoc) -> u64 {
    let mut hasher = DefaultHasher::new();
    plan.title.hash(&mut hasher);
    plan.revision.hash(&mut hasher);
    plan.sections.len().hash(&mut hasher);
    for section in &plan.sections {
        section.heading.hash(&mut hasher);
        section.body.hash(&mut hasher);
    }
    plan.tasks.len().hash(&mut hasher);
    for task in &plan.tasks {
        task.hash(&mut hasher);
    }
    plan.questions.hash(&mut hasher);
    plan.phases.len().hash(&mut hasher);
    for phase in &plan.phases {
        phase.name.hash(&mut hasher);
        phase.tasks.hash(&mut hasher);
    }
    plan.findings.len().hash(&mut hasher);
    for finding in &plan.findings {
        finding.severity.as_db_str().hash(&mut hasher);
        finding.file.hash(&mut hasher);
        finding.line.hash(&mut hasher);
        finding.issue.hash(&mut hasher);
        finding.required_fix.hash(&mut hasher);
        finding.acceptance_tests.hash(&mut hasher);
        finding.source_ids.hash(&mut hasher);
        finding.task.hash(&mut hasher);
        finding.resolved.hash(&mut hasher);
    }
    hasher.finish()
}

pub(crate) fn todo_signature(todos: &[TodoItem]) -> u64 {
    let mut hasher = DefaultHasher::new();
    todos.len().hash(&mut hasher);
    for todo in todos {
        todo.content.hash(&mut hasher);
        todo.status.as_db_str().hash(&mut hasher);
    }
    hasher.finish()
}

fn context_signature(
    snapshot: &ContextMessageSnapshot,
    read_evidence: &[ReadEvidenceRecord],
    inspection_events: &[InspectionEventRecord],
    tool_call_identities: &[crate::provider::ToolCallIdentity],
    native_replay: &crate::agent::NativeReplaySnapshot,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    snapshot.messages.len().hash(&mut hasher);
    for (index, message) in snapshot.messages.iter().enumerate() {
        snapshot.ids.get(index).hash(&mut hasher);
        if let Ok(raw) = serde_json::to_string(message) {
            raw.hash(&mut hasher);
        }
    }
    read_evidence.hash(&mut hasher);
    inspection_events.hash(&mut hasher);
    tool_call_identities.hash(&mut hasher);
    if let Ok(raw) = serde_json::to_string(native_replay) {
        raw.hash(&mut hasher);
    }
    hasher.finish()
}

fn context_control_signature(
    controls: &HashMap<String, ContextControlState>,
    sources: &HashMap<String, Vec<ChatCompletionRequestMessage>>,
    source_stable_ids: &HashMap<String, Vec<String>>,
    compaction_events: &[CompactionEvent],
) -> u64 {
    let mut hasher = DefaultHasher::new();
    let mut control_keys = controls.keys().collect::<Vec<_>>();
    control_keys.sort();
    for key in control_keys {
        key.hash(&mut hasher);
        if let Ok(raw) = serde_json::to_string(&controls[key]) {
            raw.hash(&mut hasher);
        }
    }
    let mut source_keys = sources.keys().collect::<Vec<_>>();
    source_keys.sort();
    for key in source_keys {
        key.hash(&mut hasher);
        for message in &sources[key] {
            if let Ok(raw) = serde_json::to_string(message) {
                raw.hash(&mut hasher);
            }
        }
    }
    let mut source_id_keys = source_stable_ids.keys().collect::<Vec<_>>();
    source_id_keys.sort();
    for key in source_id_keys {
        key.hash(&mut hasher);
        source_stable_ids[key].hash(&mut hasher);
    }
    compaction_events.hash(&mut hasher);
    hasher.finish()
}

fn usage_signature(usage: UsageTotals, turns: &[UsageTurn]) -> u64 {
    let mut hasher = DefaultHasher::new();
    usage.hash(&mut hasher);
    turns.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn verification_signature(runs: &[crate::verification::VerificationRunRecord]) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Ok(raw) = serde_json::to_string(runs) {
        raw.hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn self_review_signature(runs: &[crate::self_review::SelfReviewRunRecord]) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Ok(raw) = serde_json::to_string(runs) {
        raw.hash(&mut hasher);
    }
    hasher.finish()
}

/// Hash every persisted episode field, each serialized archive message, and
/// the recall counter, so archive- or telemetry-only mutations still flush.
/// `None` (feature unwired) hashes to 0, distinct from an empty wired ledger.
fn episodes_signature(episodes: Option<&[crate::episode::Episode]>) -> u64 {
    let Some(episodes) = episodes else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    episodes.len().hash(&mut hasher);
    for episode in episodes {
        episode.seq().hash(&mut hasher);
        episode.title().hash(&mut hasher);
        episode.status().as_db_str().hash(&mut hasher);
        episode.goal().hash(&mut hasher);
        episode.card_md().hash(&mut hasher);
        episode
            .close_reason()
            .map(crate::episode::EpisodeCloseReason::as_db_str)
            .hash(&mut hasher);
        episode.start_stable_id().hash(&mut hasher);
        episode.end_stable_id().hash(&mut hasher);
        episode.marker_stable_id().hash(&mut hasher);
        episode.files_touched().hash(&mut hasher);
        episode.opened_at_ms().hash(&mut hasher);
        episode.closed_at_ms().hash(&mut hasher);
        episode.evicted_at_ms().hash(&mut hasher);
        episode.evicted_tokens().hash(&mut hasher);
        episode.recall_count().hash(&mut hasher);
        episode.is_completable().hash(&mut hasher);
        episode.archive().len().hash(&mut hasher);
        episode.archive_signature().hash(&mut hasher);
    }
    hasher.finish()
}

fn hash_tool_activity(activity: &ToolActivity, hasher: &mut DefaultHasher) {
    activity.id.hash(hasher);
    activity.name.hash(hasher);
    activity.arguments.hash(hasher);
    activity.status.as_db_str().hash(hasher);
    activity.result.hash(hasher);
    activity.timing.finished_at_ms.is_some().hash(hasher);
    if let Ok(payload) = serde_json::to_string(&activity.tool_result) {
        payload.hash(hasher);
    }
    activity.timing.started_at_ms.hash(hasher);
    activity.timing.finished_at_ms.hash(hasher);
    activity.timing.legacy_duration_ms.hash(hasher);
    if let Some(diff) = &activity.diff {
        diff.path.hash(hasher);
        format!("{:?}", diff.status).hash(hasher);
        diff.hunks.len().hash(hasher);
        diff.truncated.hash(hasher);
        diff.old_size.hash(hasher);
        diff.new_size.hash(hasher);
    }
}

fn hash_text(tag: &str, text: &str, hasher: &mut DefaultHasher) {
    tag.hash(hasher);
    text.hash(hasher);
}

fn hash_transcript_item(item: &TranscriptItem, hasher: &mut DefaultHasher) {
    match item {
        TranscriptItem::UserImageMessage { text, images } => {
            "user_image".hash(hasher);
            text.hash(hasher);
            images.hash(hasher);
        }
        TranscriptItem::ReviewMessage {
            text,
            run_id,
            comments,
        } => {
            "review".hash(hasher);
            text.hash(hasher);
            run_id.hash(hasher);
            comments.hash(hasher);
        }
        TranscriptItem::UserMessage { text } => hash_text("user", text, hasher),
        TranscriptItem::FollowUpMessage(message) => {
            "followup".hash(hasher);
            message.hash(hasher);
        }
        TranscriptItem::QueuedUserMessage { id, text, delivery } => {
            "queued_user".hash(hasher);
            id.hash(hasher);
            text.hash(hasher);
            delivery.pending_label().hash(hasher);
        }
        TranscriptItem::AssistantMessage { text } => hash_text("assistant", text, hasher),
        TranscriptItem::ReasoningSummary { text } => hash_text("thinking", text, hasher),
        TranscriptItem::ToolActivity(activity) => {
            "tool".hash(hasher);
            hash_tool_activity(activity, hasher);
        }
        TranscriptItem::CommandOutput { kind, text } => {
            "command".hash(hasher);
            kind.as_db_str().hash(hasher);
            text.hash(hasher);
        }
        TranscriptItem::CompletionReport(report) => {
            "completion_report".hash(hasher);
            if let Ok(raw) = serde_json::to_string(report) {
                raw.hash(hasher);
            }
        }
        TranscriptItem::ExecutionGroup(group) => hash_execution_group(group, hasher),

        TranscriptItem::Error { error } => {
            "error".hash(hasher);
            error.title.hash(hasher);
            error.detail.hash(hasher);
        }
        TranscriptItem::Edit { text } => hash_text("edit", text, hasher),
        TranscriptItem::TodoUpdate { text } => hash_text("todo", text, hasher),
        TranscriptItem::WorkLog { text } => hash_text("worklog", text, hasher),
        TranscriptItem::PeerMessage {
            source_message_id,
            session_id,
            outgoing,
            text,
        } => {
            "peer_message".hash(hasher);
            source_message_id.hash(hasher);
            session_id.hash(hasher);
            outgoing.hash(hasher);
            text.hash(hasher);
        }
    }
}

fn hash_execution_group(group: &crate::protocol::ExecutionGroup, hasher: &mut DefaultHasher) {
    "group".hash(hasher);
    group.id.hash(hasher);
    group.finished.hash(hasher);
    group.tools.len().hash(hasher);
    for activity in &group.tools {
        hash_tool_activity(activity, hasher);
    }
}
