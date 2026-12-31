mod protocol;

use std::ops::{Index, IndexMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use unicode_segmentation::UnicodeSegmentation;

use crate::tui::event::{CommandOutputKind, UiError};

/// A position inside the transcript: an item index plus a grapheme offset
/// into that item's rendered, selectable text. `width` is the card-body width
/// used to render that text, so copy uses the same Markdown layout the pointer
/// hit. `grapheme == usize::MAX` is the "whole item" sentinel used for tool
/// cards (which deliberately stay item-granular).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptPosition {
    pub item: usize,
    pub grapheme: usize,
    pub width: usize,
}

impl TranscriptPosition {
    pub fn is_whole(self) -> bool {
        self.grapheme == usize::MAX
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptSelection {
    pub anchor: TranscriptPosition,
    pub caret: TranscriptPosition,
}

impl TranscriptSelection {
    pub fn range(self) -> (TranscriptPosition, TranscriptPosition) {
        match self.anchor.item.cmp(&self.caret.item) {
            std::cmp::Ordering::Less => (self.anchor, self.caret),
            std::cmp::Ordering::Greater => (self.caret, self.anchor),
            std::cmp::Ordering::Equal => {
                if self.anchor.grapheme <= self.caret.grapheme {
                    (self.anchor, self.caret)
                } else {
                    (self.caret, self.anchor)
                }
            }
        }
    }

    /// True when the given item is inside the selection by index only -
    /// no per-grapheme resolution. Used for tool cards and for
    /// "this item is fully bracketed" detection in the renderer.
    pub fn contains_item(self, index: usize) -> bool {
        let (start, end) = self.range();
        index >= start.item && index <= end.item
    }
}

/// How a single transcript item should be painted with respect to the
/// active selection. Resolved once per item by `item_selection_state`
/// and threaded into the render pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSelection {
    /// Not selected.
    None,
    /// The whole card paints with the selection background.
    Whole,
    /// Only graphemes `[start, end)` inside the body text are highlighted.
    /// `start < end`; both are clamped to the item's grapheme count by
    /// the renderer.
    Range { start: usize, end: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Position,
    Word,
    Line,
}

#[derive(Debug, Clone)]
pub enum TranscriptItem {
    UserMessage {
        text: String,
    },
    ReviewMessage {
        text: String,
        run_id: String,
        comments: Vec<crate::protocol::SentReview>,
    },
    UserImageMessage {
        text: String,
        images: Vec<crate::protocol::ImageReference>,
    },
    FollowUpMessage(crate::protocol::FollowUpMessage),
    QueuedUserMessage {
        id: u64,
        text: String,
        delivery: crate::tui::app::FollowUpDelivery,
    },
    AssistantMessage {
        text: String,
    },
    ReasoningSummary {
        text: String,
    },
    ToolActivity(ToolActivity),
    CommandOutput {
        kind: CommandOutputKind,
        text: String,
    },
    /// Durable, typed terminal evidence for one foreground run.
    CompletionReport(Box<crate::completion_report::CompletionReport>),
    ExecutionGroup(ExecutionGroup),
    Error {
        error: UiError,
    },
    Edit {
        text: String,
    },
    TodoUpdate {
        text: String,
    },
    /// A short internal scratch note the model emitted as pre-tool
    /// narration (e.g. "Need edit.") that was downgraded from an
    /// `AssistantMessage` so it reads as a quiet work-log breadcrumb
    /// rather than a user-facing reply. The full text stays available
    /// via the Enter→detail modal.
    WorkLog {
        text: String,
    },
    /// Inter-agent chat (peers P2): a message exchanged with another bonsai
    /// session in this project, rendered blue in the conversation flow.
    /// `session_id` is the other end — the sender when incoming, the recipient
    /// when `outgoing`.
    PeerMessage {
        /// Durable inbox row id for incoming messages. Outgoing echoes have no
        /// source id and are never part of delivery acknowledgement.
        source_message_id: Option<i64>,
        session_id: i64,
        outgoing: bool,
        text: String,
    },
}

impl TranscriptItem {
    pub(crate) fn counts_toward_checkpoint(&self) -> bool {
        !self.is_suppressed()
            && !matches!(self, Self::QueuedUserMessage { .. })
            && !matches!(self, Self::FollowUpMessage(message) if message.state != crate::protocol::FollowUpState::Delivered)
    }

    pub(crate) fn is_suppressed(&self) -> bool {
        match self {
            Self::AssistantMessage { text }
            | Self::ReasoningSummary { text }
            | Self::WorkLog { text }
            | Self::PeerMessage { text, .. } => text.trim().is_empty(),
            Self::CommandOutput {
                kind: CommandOutputKind::Status,
                text,
            } => is_noisy_context_fallback_status(text),
            Self::ExecutionGroup(group) => group.tools.is_empty(),
            _ => false,
        }
    }
}

/// Whether a short assistant message is internal scratch / a note-to-self
/// (e.g. "Need edit.", "Use line exact.") rather than something worth
/// showing the user as a reply. Conservative: defaults to `false`, so
/// anything that looks like real narration or a genuine answer stays an
/// `AssistantMessage`. The structural caller (only reclassifying text that
/// is immediately followed by a tool group) is the real safety net — a
/// genuine final answer is never followed by a tool call, so this heuristic
/// only ever sees pre-tool narration.
pub(crate) fn is_scratch_fragment(text: &str) -> bool {
    let t = text.trim();
    // Real content: multi-line, long, or carrying code/paths.
    if t.is_empty() || t.contains('\n') || t.chars().count() > 80 {
        return false;
    }
    if t.contains("```") || looks_like_path(t) {
        return false;
    }
    let words = t.split_whitespace().count();
    if words > 8 {
        return false;
    }
    // Allowlist: genuine short user-facing messages stay assistant messages.
    const FINAL_ANSWER_LEADS: &[&str] = &[
        "Done", "Fixed", "Added", "Updated", "Removed", "Here", "I ", "I'll", "I've", "The ",
        "This ", "That ", "It ", "Yes", "No", "Sorry", "All ", "Looks", "Nothing",
    ];
    if starts_with_any_ci(t, FINAL_ANSWER_LEADS) {
        return false;
    }
    const SCRATCH_LEADS: &[&str] = &[
        "Need",
        "Needs",
        "Want",
        "Gonna",
        "Lemme",
        "Use ",
        "Do one",
        "One by one",
        "Then",
        "Next",
        "Also",
        "Maybe",
        "Probably",
        "Actually",
        "Wait",
        "Hmm",
        "Let me check",
        "Let me look",
        "Let me see",
    ];
    let ends_terminal = t.ends_with('.') || t.ends_with("...") || t.ends_with('…');
    if !ends_terminal {
        return false;
    }
    starts_with_any_ci(t, SCRATCH_LEADS)
}

fn starts_with_any_ci(text: &str, leads: &[&str]) -> bool {
    leads.iter().any(|lead| {
        text.get(..lead.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(lead))
    })
}

/// Heuristic: does the text contain a path-like token (a slash between
/// non-space chars, or a bare `name.ext`)? Such messages are real
/// answers ("Fixed config.rs."), not scratch.
fn looks_like_path(text: &str) -> bool {
    text.split_whitespace().any(|tok| {
        let tok = tok.trim_end_matches(['.', ',', ')', ':', ';']);
        (tok.contains('/') && !tok.starts_with('/'))
            || (tok.contains('.')
                && tok.rsplit('.').next().is_some_and(|ext| {
                    (1..=4).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphabetic())
                }))
    })
}

pub(crate) fn is_noisy_context_fallback_status(text: &str) -> bool {
    text.starts_with("[context] prompt estimate ")
        && text.contains("continuing with heuristic fallback")
}

#[derive(Debug, Clone)]
pub struct ExecutionGroup {
    pub id: u64,
    pub finished_at: Option<Instant>,
    pub tools: Vec<ToolActivity>,
}

impl ExecutionGroup {
    pub(crate) fn new(id: u64, _started_at: Instant) -> Self {
        Self {
            id,
            finished_at: None,
            tools: Vec::new(),
        }
    }

    pub(crate) fn tool_counts(&self) -> (usize, usize, usize, usize) {
        self.tools
            .iter()
            .fold((0, 0, 0, 0), |acc, activity| match activity.status {
                ToolStatus::Running => (acc.0, acc.1, acc.2 + 1, acc.3 + 1),
                ToolStatus::Succeeded => (acc.0 + 1, acc.1, acc.2, acc.3 + 1),
                ToolStatus::Failed | ToolStatus::Interrupted => {
                    (acc.0, acc.1 + 1, acc.2, acc.3 + 1)
                }
            })
    }

    /// How many of the unsuccessful calls the user refused.
    pub(crate) fn denied_count(&self) -> usize {
        self.tools.iter().filter(|tool| tool.denied()).count()
    }

    pub(crate) fn tool_indices(&self) -> std::ops::Range<usize> {
        0..self.tools.len()
    }

    fn selected_tool_index(&self, selected_tool: usize) -> Option<usize> {
        if selected_tool < self.tools.len() {
            Some(selected_tool)
        } else {
            None
        }
    }

    pub(crate) fn selected_tool(&self, selected_tool: usize) -> Option<&ToolActivity> {
        self.selected_tool_index(selected_tool)
            .and_then(|index| self.tools.get(index))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineToolSelection {
    pub group_id: u64,
    pub selected_tool: usize,
}

/// Persisted wall-clock chronology for one tool call (#166).
///
/// Endpoints are epoch milliseconds captured once at the call's lifecycle
/// events and never moved afterward: [`Self::started_at_ms`] is stamped at
/// entry, [`Self::finished_at_ms`] at its first terminal transition. Later
/// completion or duplicate events may refresh presentation data but cannot
/// rewrite chronology. Clock rollback is evidence, not an error — a negative
/// signed duration is preserved end-to-end. The monotonic `Instant` fields on
/// [`ToolActivity`] stay process-local display evidence and never normalize
/// this record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolCallTiming {
    /// Epoch-ms start, captured at lifecycle entry. Batched calls share the
    /// batch's single capture.
    pub started_at_ms: Option<i64>,
    /// Epoch-ms finish, captured at the call's first terminal transition.
    /// Detached background tasks and interactive terminals carry the
    /// completion time their snapshot already holds, even when the UI
    /// observes the event later.
    pub finished_at_ms: Option<i64>,
    /// Duration persisted by pre-timing snapshots; retained verbatim while no
    /// complete wall interval exists so legacy rows round-trip unchanged.
    pub legacy_duration_ms: Option<i64>,
}

impl ToolCallTiming {
    /// Signed persisted duration: `finished_at_ms - started_at_ms`, negative
    /// when the wall clock moved backward between the endpoints. `None` while
    /// either endpoint is missing (a running call, or a legacy row whose
    /// endpoints were never captured).
    pub fn signed_duration_ms(&self) -> Option<i64> {
        Some(self.finished_at_ms? - self.started_at_ms?)
    }

    /// Stamps the wall-clock finish exactly once; later completion events
    /// never move an already-known endpoint.
    pub fn finish(&mut self, finished_at_ms: i64) {
        self.finished_at_ms.get_or_insert(finished_at_ms);
    }
}

#[derive(Debug, Clone)]
pub struct ToolActivity {
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// Canonical provider/model identity for a delegated `agent` run.
    pub delegated_model: Option<String>,
    pub status: ToolStatus,
    pub result: Option<String>,
    pub tool_result: Option<Box<crate::protocol::ToolResult>>,
    pub diff: Option<Box<crate::diff::FileDiff>>,
    pub started_at: Instant,
    pub finished_at: Option<Instant>,
    /// Persisted wall-clock chronology; see [`ToolCallTiming`].
    pub timing: ToolCallTiming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileRead {
    Read,
    Region,
    Symbol,
}

impl FileRead {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Region => "read_region",
            Self::Symbol => "read_symbol",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Read => "Read",
            Self::Region => "Region",
            Self::Symbol => "Symbol",
        }
    }
}

impl ToolActivity {
    pub(crate) fn file_read(&self) -> Option<FileRead> {
        [FileRead::Read, FileRead::Region, FileRead::Symbol]
            .into_iter()
            .find(|kind| self.name == kind.name())
    }

    pub(crate) fn is_task_update(&self) -> bool {
        matches!(self.name.as_str(), "todowrite" | "todo_write")
    }

    /// A preview is not evidence that a write succeeded. Legacy sessions
    /// without a structured result retain their terminal activity status.
    pub(crate) fn accepted_edit(&self) -> bool {
        self.status == ToolStatus::Succeeded
            && self.diff.is_some()
            && self
                .tool_result
                .as_deref()
                .is_none_or(|r| r.status.is_success() && r.denied_request_id.is_none())
    }

    /// What this call did to the project: an accepted edit, or the files a
    /// shell command changed, even when that command then failed.
    pub(crate) fn recorded_changes(&self) -> Option<&crate::diff::FileDiff> {
        if self.accepted_edit() {
            return self.diff.as_deref();
        }
        self.tool_result.as_deref()?.changes.as_deref()
    }

    /// The diff to show for this call. Unlike [`Self::recorded_changes`], it
    /// includes an edit that was only proposed.
    pub(crate) fn shown_diff(&self) -> Option<&crate::diff::FileDiff> {
        self.diff.as_deref().or_else(|| self.recorded_changes())
    }

    /// The user refused this call, so it never ran.
    pub(crate) fn denied(&self) -> bool {
        self.status == ToolStatus::Failed
            && self.tool_result.as_deref().is_some_and(|result| {
                result.status == crate::protocol::ToolExecutionStatus::Failed
                    && result.denied_request_id.is_some()
            })
    }

    /// Trust the structured tool result, never a line of command output.
    pub(crate) fn failure_label(&self) -> Option<String> {
        use crate::protocol::{ToolExecutionStatus as Status, ToolResultContent};
        if self.status == ToolStatus::Interrupted {
            return Some("interrupted".into());
        }
        if self.status != ToolStatus::Failed {
            return None;
        }
        let result = self.tool_result.as_deref()?;
        if result.status == Status::Skipped {
            return Some("skipped".into());
        }
        if result.status != Status::Failed {
            return None;
        }
        if result.denied_request_id.is_some() {
            return Some("denied".into());
        }
        match &result.content {
            ToolResultContent::Command {
                timed_out: true, ..
            } => Some("timed out".into()),
            ToolResultContent::Command {
                exit_code: Some(code),
                ..
            } if *code != 0 => Some(format!("exit {code}")),
            _ => None,
        }
    }

    pub(crate) fn new(id: String, name: String, arguments: String, started_at: Instant) -> Self {
        Self {
            id,
            name,
            arguments,
            delegated_model: None,
            status: ToolStatus::Running,
            result: None,
            tool_result: None,
            diff: None,
            started_at,
            finished_at: None,
            // The wall start rides the same lifecycle entry as the monotonic
            // clock so a flush before the first finish still persists a real
            // start instead of re-anchoring one at snapshot time.
            timing: ToolCallTiming {
                started_at_ms: Some(crate::util::time::now_ms()),
                ..ToolCallTiming::default()
            },
        }
    }

    pub(crate) fn is_command(&self) -> bool {
        self.name == "bash"
            || self.tool_result.as_ref().is_some_and(|result| {
                matches!(
                    result.content,
                    crate::protocol::ToolResultContent::Command { .. }
                )
            })
    }

    /// Only the measured foreground interval is comparable across sibling
    /// commands. Restored Instants and wall endpoints include approval time.
    pub(crate) fn command_interval(&self) -> Option<std::ops::Range<u64>> {
        use crate::protocol::ToolExecutionStatus;
        let result = self.tool_result.as_deref()?;
        if self.status == ToolStatus::Running
            || matches!(
                result.status,
                ToolExecutionStatus::Skipped | ToolExecutionStatus::Started
            )
            || result.denied_request_id.is_some()
        {
            return None;
        }
        let execution = result.execution?;
        let end = execution.started_at_ms.checked_add(execution.duration_ms)?;
        // Keep the interval representable by the browser's integer clock.
        (end < 1 << 53).then_some(execution.started_at_ms..end)
    }

    /// Activity time is meaningful for ordinary local operations and agent
    /// runs. A permission-gated operation needs a separate execution clock.
    pub(crate) fn display_duration(&self) -> Option<Duration> {
        if self.is_command() {
            let interval = self.command_interval()?;
            return Some(Duration::from_millis(interval.end - interval.start));
        }
        if self
            .tool_result
            .as_ref()
            .is_some_and(|result| result.denied_request_id.is_some())
            || self.shown_diff().is_some()
            || self
                .result
                .as_deref()
                .is_some_and(|text| text.starts_with("[authorization]"))
        {
            return None;
        }
        let timed = match self.name.as_str() {
            "agent" | "glob" | "symbol_search" | "project_info" | "read_docs" | "todowrite"
            | "todo_write" => true,
            "read" | "read_region" | "read_symbol" | "grep" => self.tool_result.is_some(),
            _ => false,
        };
        timed.then(|| self.duration())
    }

    /// Lifecycle duration for persistence. May include queueing and approval.
    pub fn duration(&self) -> Duration {
        self.finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started_at)
    }

    /// Compact model-only label used by delegated-agent transcript surfaces.
    pub fn delegated_model_name(&self) -> Option<&str> {
        let model = self.delegated_model.as_deref()?;
        let model = model.split_once(':').map_or(model, |(_, model)| model);
        Some(model.rsplit('/').next().unwrap_or(model))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Succeeded,
    Failed,
    Interrupted,
}

crate::impl_db_enum!(ToolStatus {
    Running => "running",
    Succeeded => "succeeded",
    Failed => "failed",
    Interrupted => "interrupted",
} else Running);

#[cfg(test)]
mod tool_call_timing_tests {
    use super::ToolCallTiming;

    #[test]
    fn finish_stamps_once_and_duration_is_signed() {
        let mut timing = ToolCallTiming {
            started_at_ms: Some(1_000),
            ..ToolCallTiming::default()
        };
        // Running: no complete interval yet.
        assert_eq!(timing.signed_duration_ms(), None);

        // First terminal transition stamps; clock rollback is evidence.
        timing.finish(750);
        // A later duplicate completion must not move the endpoint.
        timing.finish(2_000);
        assert_eq!(timing.finished_at_ms, Some(750));
        assert_eq!(timing.signed_duration_ms(), Some(-250));
    }
}

impl ToolStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "done",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
        }
    }

    pub(crate) const fn from_execution_status(status: crate::output::ToolExecutionStatus) -> Self {
        match status {
            crate::output::ToolExecutionStatus::Succeeded => Self::Succeeded,
            crate::output::ToolExecutionStatus::Interrupted => Self::Interrupted,
            crate::output::ToolExecutionStatus::Started => Self::Running,
            crate::output::ToolExecutionStatus::Failed
            | crate::output::ToolExecutionStatus::Skipped => Self::Failed,
        }
    }
}

/// Process-wide id source for [`ItemStamp::id`]. Global — never per-model —
/// so a model rebuilt from a snapshot (`TranscriptModel::from(vec)` on session
/// restore) can never mint ids that alias a previous model's items and let the
/// transcript layout cache serve stale lines under a recycled identity.
static NEXT_ITEM_ID: AtomicU64 = AtomicU64::new(0);

fn alloc_item_id() -> u64 {
    NEXT_ITEM_ID.fetch_add(1, Ordering::Relaxed)
}

/// Local observation of the stream. Restored transcripts have no timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningTime {
    Streaming(Instant),
    Finished(Duration),
}

/// Cache identity of one transcript item: a process-unique `id` plus a `rev`
/// that bumps on every potential mutation. The transcript layout cache
/// re-renders an item iff its stamp (or its render options) changed, so any
/// mutation path that could alter rendered output must bump here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ItemStamp {
    pub(crate) id: u64,
    pub(crate) rev: u32,
    reasoning: Option<ReasoningTime>,
}

impl ItemStamp {
    fn fresh() -> Self {
        Self {
            id: alloc_item_id(),
            rev: 0,
            reasoning: None,
        }
    }

    pub(crate) fn reasoning_duration(self) -> Option<Duration> {
        match self.reasoning {
            Some(ReasoningTime::Finished(duration)) => Some(duration),
            _ => None,
        }
    }

    fn bump(&mut self) {
        self.rev = self.rev.wrapping_add(1);
    }
}

#[derive(Debug, Default)]
pub struct TranscriptModel {
    items: Vec<TranscriptItem>,
    /// Index-parallel to `items`; every mutator keeps the two in lockstep.
    meta: Vec<ItemStamp>,
    assistant_messages: usize,
    /// Cheap content fingerprint bumped by every mutator. The periodic snapshot
    /// flush compares it to skip an unchanged interval in O(1) (#171).
    revision: u64,
    /// Cached shared snapshot for the persistence handoff, keyed by the revision
    /// it was built at. Rebuilt only when the content actually changed, so an
    /// unchanged interval hands the writer a refcount bump, never a deep clone.
    shared: std::cell::RefCell<Option<(u64, Arc<Vec<TranscriptItem>>)>>,
    changed_files:
        std::cell::OnceCell<std::collections::BTreeMap<String, Option<crate::diff::DiffStats>>>,
}

impl Clone for TranscriptModel {
    /// Deliberately not derived: a clone allocates fresh stamps. Stamps are
    /// cache identities, and two live models sharing ids would let a layout
    /// cache keyed on one serve rendered lines for the other. The shared
    /// snapshot is rebuilt lazily rather than aliased, so a clone can never
    /// hand a writer the original's cached items.
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            meta: self
                .meta
                .iter()
                .map(|stamp| ItemStamp {
                    reasoning: stamp.reasoning,
                    ..ItemStamp::fresh()
                })
                .collect(),
            assistant_messages: self.assistant_messages,
            revision: self.revision,
            shared: std::cell::RefCell::new(None),
            changed_files: Default::default(),
        }
    }
}

impl TranscriptModel {
    fn count_assistant_messages(items: &[TranscriptItem]) -> usize {
        items
            .iter()
            .filter(|item| matches!(item, TranscriptItem::AssistantMessage { .. }))
            .count()
    }

    const fn is_assistant_message(item: &TranscriptItem) -> bool {
        matches!(item, TranscriptItem::AssistantMessage { .. })
    }

    pub fn as_slice(&self) -> &[TranscriptItem] {
        &self.items
    }

    /// Content fingerprint of the transcript; bumped by every mutator.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Shared, immutable snapshot of the items for the persistence handoff.
    ///
    /// O(1) while the transcript is unchanged — the cached `Arc` is handed over
    /// by refcount, so a repeated unchanged interval copies nothing at all. A
    /// changed revision rebuilds the vector once (an O(items) pass that still
    /// shares nothing deep, and is what the pre-#171 capture did on *every*
    /// interval on top of the agent state); the next unchanged interval is O(1)
    /// again.
    pub(crate) fn shared_items(&self) -> Arc<Vec<TranscriptItem>> {
        let mut shared = self.shared.borrow_mut();
        if let Some((revision, items)) = shared.as_ref()
            && *revision == self.revision
        {
            return Arc::clone(items);
        }
        let items = Arc::new(self.items.clone());
        *shared = Some((self.revision, Arc::clone(&items)));
        items
    }

    /// Mark the content dirty for both the layout cache and the snapshot gate.
    fn touch(&mut self) {
        self.changed_files.take();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Aggregate recorded diffs once per revision, shared by sidebar layout
    /// and rendering. Status-only frames do not scan the transcript.
    pub(crate) fn changed_files(
        &self,
    ) -> &std::collections::BTreeMap<String, Option<crate::diff::DiffStats>> {
        self.changed_files.get_or_init(|| {
            let mut changed = std::collections::BTreeMap::new();
            let mut seen = std::collections::HashSet::new();
            for item in &self.items {
                if matches!(item, TranscriptItem::UserMessage { .. } | TranscriptItem::UserImageMessage {..} | TranscriptItem::ReviewMessage {..})
                    || matches!(item, TranscriptItem::FollowUpMessage(m) if m.state == crate::protocol::FollowUpState::Delivered) {
                    seen.clear();
                }
                let tools = match item {
                    TranscriptItem::ToolActivity(activity) => std::slice::from_ref(activity),
                    TranscriptItem::ExecutionGroup(group) => group.tools.as_slice(),
                    _ => continue,
                };
                for diff in tools
                    .iter()
                    .filter_map(|tool| tool.recorded_changes().map(|diff| (tool, diff)))
                    .filter(|(tool, _)| tool.id.is_empty() || seen.insert(tool.id.as_str()))
                    .map(|(_, diff)| diff)
                    .flat_map(|diff| diff.files())
                {
                    changed.entry(diff.path.clone()).or_insert_with(crate::diff::NetChange::default).push(diff);
                }
            }
            changed.into_iter().map(|(path, change)| (path, change.stats())).collect()
        })
    }

    pub fn to_vec(&self) -> Vec<TranscriptItem> {
        self.items.clone()
    }

    pub fn into_vec(self) -> Vec<TranscriptItem> {
        self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.meta.clear();
        self.assistant_messages = 0;
        self.touch();
    }

    pub fn push(&mut self, item: TranscriptItem) {
        if Self::is_assistant_message(&item) {
            self.assistant_messages = self.assistant_messages.saturating_add(1);
        }
        self.items.push(item);
        self.meta.push(ItemStamp::fresh());
        self.touch();
    }

    pub fn extend<I>(&mut self, iter: I)
    where
        I: IntoIterator<Item = TranscriptItem>,
    {
        for item in iter {
            self.push(item);
        }
    }

    pub fn insert(&mut self, index: usize, item: TranscriptItem) {
        if Self::is_assistant_message(&item) {
            self.assistant_messages = self.assistant_messages.saturating_add(1);
        }
        self.items.insert(index, item);
        self.meta.insert(index, ItemStamp::fresh());
        self.touch();
    }

    pub fn remove(&mut self, index: usize) -> TranscriptItem {
        let item = self.items.remove(index);
        self.meta.remove(index);
        if Self::is_assistant_message(&item) {
            self.assistant_messages = self.assistant_messages.saturating_sub(1);
        }
        self.touch();
        item
    }

    pub fn retain<F>(&mut self, mut f: F)
    where
        F: FnMut(&TranscriptItem) -> bool,
    {
        // Filter the pairs together so `meta` stays index-parallel by
        // construction.
        let items = std::mem::take(&mut self.items);
        let meta = std::mem::take(&mut self.meta);
        (self.items, self.meta) = items
            .into_iter()
            .zip(meta)
            .filter(|(item, _)| f(item))
            .unzip();
        self.assistant_messages = Self::count_assistant_messages(&self.items);
        self.touch();
    }

    /// Downgrade the `AssistantMessage` at `index` to a `WorkLog` note in
    /// place, keeping its index (so transcript focus/selection stay valid)
    /// and the assistant-message counter accurate. No-op if the item at
    /// `index` is not an `AssistantMessage`.
    pub(crate) fn reclassify_assistant_as_worklog(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index)
            && let TranscriptItem::AssistantMessage { text } = item
        {
            *item = TranscriptItem::WorkLog {
                text: std::mem::take(text),
            };
            self.assistant_messages = self.assistant_messages.saturating_sub(1);
            self.bump(index);
        }
    }

    pub fn get(&self, index: usize) -> Option<&TranscriptItem> {
        self.items.get(index)
    }

    /// Pessimistic revision tracking: a mutable borrow is treated as a
    /// mutation, so the layout cache re-renders this item next frame. A
    /// `get_mut` that ends up not writing costs one spurious re-render of one
    /// item — always sound, and the hot streaming-append path really does
    /// write on every call.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut TranscriptItem> {
        self.bump(index);
        self.items.get_mut(index)
    }

    pub fn last(&self) -> Option<&TranscriptItem> {
        self.items.last()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, TranscriptItem> {
        self.items.iter()
    }

    /// Pessimistic like [`Self::get_mut`], but the iterator can't tell which
    /// items the caller writes, so every stamp bumps and the whole transcript
    /// re-renders once. Reserved for rare whole-transcript passes (permission
    /// timer resets); index-precise paths must use `get_mut` instead.
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, TranscriptItem> {
        for stamp in &mut self.meta {
            stamp.bump();
        }
        self.touch();
        self.items.iter_mut()
    }

    /// Stamps for every item, index-parallel to [`Self::as_slice`]. Cache
    /// identity for the transcript layout cache.
    pub(crate) fn stamps(&self) -> &[ItemStamp] {
        debug_assert_eq!(self.items.len(), self.meta.len());
        &self.meta
    }

    fn bump(&mut self, index: usize) {
        if let Some(stamp) = self.meta.get_mut(index) {
            stamp.bump();
        }
        self.touch();
    }

    pub(crate) fn assistant_message_count(&self) -> usize {
        self.assistant_messages
    }

    /// Stop on the first answer or tool, or when a stream ends without an
    /// answer. A queued follow-up can sit after the streaming item.
    pub(crate) fn finish_reasoning(&mut self, now: Instant) {
        if let Some(index) = self.first_trailing_queued_index().checked_sub(1)
            && let Some(ReasoningTime::Streaming(start)) = self.meta[index].reasoning
        {
            self.meta[index].reasoning = Some(ReasoningTime::Finished(
                now.saturating_duration_since(start),
            ));
            self.meta[index].bump();
        }
    }

    pub(crate) fn push_item(
        &mut self,
        item: TranscriptItem,
        transcript_focus: &mut Option<usize>,
        transcript_selection: &mut Option<TranscriptSelection>,
    ) {
        if item.is_suppressed() {
            return;
        }

        if matches!(item, TranscriptItem::QueuedUserMessage { .. }) {
            self.push(item);
            return;
        }

        let now = Instant::now();
        self.finish_reasoning(now);
        let reasoning = matches!(item, TranscriptItem::ReasoningSummary { .. });
        let index = self.first_trailing_queued_index();
        if index == self.items.len() {
            self.push(item);
        } else {
            shift_positions_after_insert(transcript_focus, transcript_selection, index);
            self.insert(index, item);
        }
        if reasoning {
            self.meta[index].reasoning = Some(ReasoningTime::Streaming(now));
        }
    }

    pub(crate) fn selected_text(&self, selection: Option<TranscriptSelection>) -> Option<String> {
        let selection = selection?;
        let (start, end) = selection.range();
        let mut text = String::new();
        let mut first = true;
        for index in start.item..=end.item {
            let Some(item) = self.items.get(index) else {
                break;
            };
            let slice = transcript_slice_for(item, index, start, end);
            if slice.is_empty() {
                continue;
            }
            if !first {
                text.push_str("\n\n");
            }
            text.push_str(&slice);
            first = false;
        }
        (!text.is_empty()).then_some(text)
    }

    pub(crate) fn has_text_selection(selection: Option<TranscriptSelection>) -> bool {
        selection.is_some_and(|selection| {
            let (start, end) = selection.range();
            start.item != end.item || start.grapheme != end.grapheme
        })
    }

    pub(crate) fn collect_text(&self) -> Option<String> {
        crate::copy::collect_transcript_text(self.as_slice(), crate::copy::CopyTarget::All)
    }

    pub(crate) fn first_trailing_queued_index(&self) -> usize {
        let mut index = self.items.len();
        while index > 0
            && matches!(
                self.items[index - 1],
                TranscriptItem::QueuedUserMessage { .. }
            )
        {
            index -= 1;
        }
        index
    }
}

/// Substring of `item` that falls inside the selection `[start, end]`.
/// Whole-item endpoints and bracketed middle items return the visible body.
fn transcript_slice_for(
    item: &TranscriptItem,
    index: usize,
    start: TranscriptPosition,
    end: TranscriptPosition,
) -> String {
    let width = if index == start.item {
        start.width
    } else {
        end.width
    };
    let body = crate::tui::widgets::transcript::selection_text_for(item, width);
    let total = body.graphemes(true).count();
    let same_item = start.item == end.item;
    let start_whole = start.is_whole();
    let end_whole = end.is_whole();

    if same_item {
        let s = start.grapheme.min(total);
        let e = end.grapheme.min(total);
        grapheme_substring(&body, s, e).to_string()
    } else if index == start.item && !start_whole {
        let s = start.grapheme.min(total);
        grapheme_substring(&body, s, total).to_string()
    } else if index == end.item && !end_whole {
        let e = end.grapheme.min(total);
        grapheme_substring(&body, 0, e).to_string()
    } else {
        body
    }
}

fn grapheme_substring(text: &str, start_grapheme: usize, end_grapheme: usize) -> &str {
    let (lo, _) = text
        .grapheme_indices(true)
        .nth(start_grapheme)
        .unwrap_or((text.len(), ""));
    let (hi, _) = text
        .grapheme_indices(true)
        .nth(end_grapheme)
        .unwrap_or((text.len(), ""));
    if hi <= lo { "" } else { &text[lo..hi] }
}

impl From<Vec<TranscriptItem>> for TranscriptModel {
    fn from(items: Vec<TranscriptItem>) -> Self {
        let assistant_messages = Self::count_assistant_messages(&items);
        let meta = items.iter().map(|_| ItemStamp::fresh()).collect();
        Self {
            items,
            meta,
            assistant_messages,
            revision: 0,
            shared: std::cell::RefCell::new(None),
            changed_files: Default::default(),
        }
    }
}

impl AsRef<[TranscriptItem]> for TranscriptModel {
    fn as_ref(&self) -> &[TranscriptItem] {
        self.as_slice()
    }
}

impl Index<usize> for TranscriptModel {
    type Output = TranscriptItem;

    fn index(&self, index: usize) -> &Self::Output {
        &self.items[index]
    }
}

impl IndexMut<usize> for TranscriptModel {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        self.bump(index);
        &mut self.items[index]
    }
}

impl<'a> IntoIterator for &'a TranscriptModel {
    type Item = &'a TranscriptItem;
    type IntoIter = std::slice::Iter<'a, TranscriptItem>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl<'a> IntoIterator for &'a mut TranscriptModel {
    type Item = &'a mut TranscriptItem;
    type IntoIter = std::slice::IterMut<'a, TranscriptItem>;

    fn into_iter(self) -> Self::IntoIter {
        // Routes through `iter_mut` so the pessimistic bump-all revision
        // tracking applies to `for item in &mut model` loops too.
        self.iter_mut()
    }
}

fn shift_positions_after_insert(
    transcript_focus: &mut Option<usize>,
    transcript_selection: &mut Option<TranscriptSelection>,
    index: usize,
) {
    if let Some(focus) = *transcript_focus
        && focus >= index
    {
        *transcript_focus = Some(focus.saturating_add(1));
    }
    if let Some(selection) = transcript_selection {
        shift_position_after_insert(&mut selection.anchor, index);
        shift_position_after_insert(&mut selection.caret, index);
    }
}

fn shift_position_after_insert(position: &mut TranscriptPosition, index: usize) {
    if position.item >= index {
        position.item = position.item.saturating_add(1);
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::{TranscriptItem, TranscriptModel};

    fn text_item(text: &str) -> TranscriptItem {
        TranscriptItem::AssistantMessage {
            text: text.to_string(),
        }
    }

    #[test]
    fn reasoning_preview_freezes_elapsed_time_and_discards_retry_timing() {
        use std::time::Duration;

        let mut model = TranscriptModel::default();
        let thought = || TranscriptItem::ReasoningSummary {
            text: "checking".into(),
        };
        model.push_item(thought(), &mut None, &mut None);
        let Some(super::ReasoningTime::Streaming(start)) = model.stamps()[0].reasoning else {
            panic!("expected a live observation");
        };
        let duration = Duration::from_secs(3);
        model.finish_reasoning(start + duration);
        let stamp = model.stamps()[0];
        model.finish_reasoning(start + duration * 2);
        assert_eq!(model.stamps()[0], stamp);
        assert_eq!(stamp.reasoning_duration(), Some(duration));
        assert_eq!(
            model.clone().stamps()[0].reasoning_duration(),
            Some(duration)
        );
        model.remove(0);
        model.push_item(thought(), &mut None, &mut None);
        assert_eq!(model.stamps()[0].reasoning_duration(), None);
        assert_ne!(model.stamps()[0].id, stamp.id);
    }

    #[test]
    fn stamps_stay_lockstep_across_mutators() {
        let mut model = TranscriptModel::default();
        model.push(text_item("a"));
        model.push(text_item("b"));
        model.insert(1, text_item("c"));
        assert_eq!(model.stamps().len(), model.len());

        let ids: Vec<u64> = model.stamps().iter().map(|stamp| stamp.id).collect();
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            ids.len(),
            "ids must be unique"
        );

        // Removal drops the stamp at the same index.
        let before = model.stamps().to_vec();
        model.remove(1);
        assert_eq!(model.stamps(), &[before[0], before[2]]);

        // Retain filters stamps by the same mask as items.
        model.push(text_item("keep"));
        let keep_stamp = model.stamps()[model.len() - 1];
        model.retain(
            |item| matches!(item, TranscriptItem::AssistantMessage { text } if text == "keep"),
        );
        assert_eq!(model.stamps(), &[keep_stamp]);

        model.clear();
        assert!(model.stamps().is_empty());
    }

    #[test]
    fn get_mut_bumps_only_its_index() {
        let mut model = TranscriptModel::default();
        model.push(text_item("a"));
        model.push(text_item("b"));
        let before = model.stamps().to_vec();

        model.get_mut(1);

        let after = model.stamps();
        assert_eq!(after[0], before[0]);
        assert_eq!(after[1].id, before[1].id);
        assert_eq!(after[1].rev, before[1].rev + 1);
    }

    #[test]
    fn iter_mut_bumps_every_stamp() {
        let mut model = TranscriptModel::default();
        model.push(text_item("a"));
        model.push(text_item("b"));
        let before = model.stamps().to_vec();

        for _item in &mut model {}

        for (stamp, old) in model.stamps().iter().zip(&before) {
            assert_eq!(stamp.id, old.id);
            assert_eq!(stamp.rev, old.rev + 1);
        }
    }

    #[test]
    fn reclassify_bumps_the_reclassified_index() {
        let mut model = TranscriptModel::default();
        model.push(text_item("Need edit."));
        let before = model.stamps()[0];

        model.reclassify_assistant_as_worklog(0);

        assert_eq!(model.stamps()[0].rev, before.rev + 1);
    }

    #[test]
    fn from_vec_and_clone_allocate_fresh_ids() {
        let items = vec![text_item("a"), text_item("b")];
        let first = TranscriptModel::from(items.clone());
        let second = TranscriptModel::from(items);
        let cloned = first.clone();

        let mut seen = std::collections::HashSet::new();
        for model in [&first, &second, &cloned] {
            for stamp in model.stamps() {
                assert!(
                    seen.insert(stamp.id),
                    "id {} reused across models",
                    stamp.id
                );
            }
        }
        assert_eq!(cloned.len(), first.len());
        assert_eq!(cloned.assistant_message_count(), 2);
    }
}

#[cfg(test)]
mod tool_status_tests {
    use super::{ToolStatus, TranscriptItem, TranscriptModel, is_scratch_fragment};

    #[test]
    fn tool_status_db_strings_roundtrip() {
        for (status, db, label) in [
            (ToolStatus::Running, "running", "running"),
            (ToolStatus::Succeeded, "succeeded", "done"),
            (ToolStatus::Failed, "failed", "failed"),
            (ToolStatus::Interrupted, "interrupted", "interrupted"),
        ] {
            assert_eq!(status.as_db_str(), db);
            assert_eq!(ToolStatus::from_db_str(db), status);
            assert_eq!(status.label(), label);
        }
        assert_eq!(ToolStatus::from_db_str("unknown"), ToolStatus::Running);
    }

    #[test]
    fn transcript_model_tracks_assistant_message_count() {
        let mut transcript = TranscriptModel::default();
        transcript.push(TranscriptItem::AssistantMessage {
            text: "one".to_string(),
        });
        transcript.push(TranscriptItem::CommandOutput {
            kind: crate::tui::event::CommandOutputKind::Status,
            text: "status".to_string(),
        });
        transcript.insert(
            1,
            TranscriptItem::AssistantMessage {
                text: "two".to_string(),
            },
        );
        assert_eq!(transcript.assistant_message_count(), 2);

        transcript.remove(0);
        assert_eq!(transcript.assistant_message_count(), 1);

        transcript.retain(|item| !matches!(item, TranscriptItem::AssistantMessage { .. }));
        assert_eq!(transcript.assistant_message_count(), 0);

        let transcript = TranscriptModel::from(vec![
            TranscriptItem::AssistantMessage {
                text: "loaded".to_string(),
            },
            TranscriptItem::ReasoningSummary {
                text: "thinking".to_string(),
            },
        ]);
        assert_eq!(transcript.assistant_message_count(), 1);
    }

    #[test]
    fn is_scratch_fragment_flags_telegraphic_notes() {
        // The real leaks observed live.
        for note in [
            "Need edit.",
            "Need tail.",
            "Need builder field.",
            "Use line exact.",
            "Do one by one exact.",
        ] {
            assert!(is_scratch_fragment(note), "{note:?} should be scratch");
        }
    }

    #[test]
    fn is_scratch_fragment_keeps_genuine_messages() {
        // Genuine short answers, code/path references, questions, long
        // narration, and verb-led status lines must stay assistant messages.
        for keep in [
            "Done.",
            "Fixed the typo in config.rs.",
            "All tests pass.",
            "Refactoring the parser to handle nested groups.",
            "Running tests.",
            "Run tests.",
            "Checking format.",
            "Running the test suite now.",
            "Which file did you mean?",
            "I'll update the reducer next.",
            "",
            "Need to edit a few files,\nthen run the tests.", // multi-line
        ] {
            assert!(
                !is_scratch_fragment(keep),
                "{keep:?} should NOT be treated as scratch"
            );
        }
    }

    #[test]
    fn reclassify_assistant_as_worklog_swaps_in_place_and_decrements_count() {
        let mut transcript = TranscriptModel::default();
        transcript.push(TranscriptItem::UserMessage {
            text: "go".to_string(),
        });
        transcript.push(TranscriptItem::AssistantMessage {
            text: "Need edit.".to_string(),
        });
        assert_eq!(transcript.assistant_message_count(), 1);

        transcript.reclassify_assistant_as_worklog(1);

        assert_eq!(transcript.assistant_message_count(), 0);
        assert!(matches!(
            transcript.get(1),
            Some(TranscriptItem::WorkLog { text }) if text == "Need edit."
        ));
        // The user message at index 0 is untouched (index stability).
        assert!(matches!(
            transcript.get(0),
            Some(TranscriptItem::UserMessage { .. })
        ));

        // No-op on a non-assistant item.
        transcript.reclassify_assistant_as_worklog(0);
        assert!(matches!(
            transcript.get(0),
            Some(TranscriptItem::UserMessage { .. })
        ));
    }
}
