use std::sync::{Arc, Mutex};

use crate::completion_report::{CompletionEvidenceCollector, CompletionEvidenceSnapshot};
use crate::interaction::InteractionRequest;
use crate::output::{OutputSink, ToolCallStart, ToolExecutionStatus};
use crate::protocol::inspection::{InspectionId, InspectionKind, InspectionState, ToolInspection};
use crate::protocol::{ToolResult, TranscriptItem};
use crate::runtime::transcript::TranscriptRecorder;
use tokio::sync::broadcast;

#[derive(Debug, Clone)]
pub(crate) enum SessionEvent {
    ResyncRequired,
    UserMessage(String),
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
    FollowUpDelivered(crate::protocol::FollowUpMessage),
    MessageDelivery {
        run_id: String,
        request_id: String,
        state: String,
    },
    AssistantDelta(String),
    AssistantDone,
    /// More of the answer while it is still being written. Provisional: the
    /// next `AssistantDelta` carries the final text and replaces all of it.
    AssistantDraft(String),
    AssistantDraftWithdrawn,
    ReasoningDelta(String),
    AttemptStarted,
    AttemptDiscarded,
    ToolStarted {
        call: ToolCallStart,
        timing: crate::protocol::ToolCallTiming,
    },
    ToolOutput {
        id: String,
        text: String,
    },
    Usage {
        prompt_tokens: u64,
        completion_tokens: u64,
        cost_micros: Option<u64>,
        context: ContextSize,
    },
    Plan(Box<crate::plan::PlanDoc>),
    Todos(Vec<crate::todo::TodoItem>),
    Goal(Option<crate::goal::GoalRecord>),
    Completion(Box<crate::completion_report::CompletionReport>),
    ToolResult {
        id: String,
        result: Box<ToolResult>,
        timing: crate::protocol::ToolCallTiming,
    },
    InspectionUpdated(ToolInspection),
    Status(String),
    Notice(String),
    Error(String),
    Interaction(InteractionRequest),
    InteractionResolved(u64),
    Lifecycle {
        run_id: Option<String>,
        state: String,
    },
}

/// How full the context window is, small enough to travel with usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ContextSize {
    pub(crate) used: usize,
    pub(crate) limit: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct OrderedEvent {
    pub(crate) sequence: u64,
    pub(crate) event: SessionEvent,
}

/// Transcript metadata and its receiver share the same publication fence.
#[derive(Debug)]
pub(crate) struct Subscription {
    pub(crate) watermark: u64,
    pub(crate) transcript: Vec<TranscriptItem>,
    pub(crate) total: usize,
    pub(crate) offset: usize,
    pub(crate) attempt_start: Option<usize>,
    pub(crate) queued_followups: Vec<String>,
    pub(crate) status: Option<String>,
    /// Provisional answer text published so far.
    pub(crate) draft: Option<String>,
    pub(crate) events: broadcast::Receiver<OrderedEvent>,
}

/// Build session totals in chronological order, before a transcript is paged.
/// Keep each tool's receipt intact for Review, including edits that cancel out.
#[derive(Debug, Default)]
pub(super) struct RecordedChanges(std::collections::BTreeMap<String, crate::diff::NetChange>);

impl RecordedChanges {
    pub(super) fn restore(transcript: &mut [TranscriptItem]) -> Self {
        let mut totals = Self::default();
        for item in transcript {
            let tools = match item {
                TranscriptItem::ToolActivity(tool) => std::slice::from_mut(tool),
                TranscriptItem::ExecutionGroup(group) => &mut group.tools[..],
                _ => continue,
            };
            for tool in tools {
                if tool.status == crate::protocol::ToolStatus::Succeeded
                    && tool
                        .tool_result
                        .as_ref()
                        .is_none_or(|r| r.status.is_success() && r.denied_request_id.is_none())
                    && let Some(diff) = tool.diff.as_deref_mut()
                {
                    totals.record(diff);
                } else if let Some(result) = tool.tool_result.as_deref_mut() {
                    totals.result(result);
                }
            }
        }
        totals
    }

    fn result(&mut self, result: &mut ToolResult) {
        if result.status.is_success()
            && result.denied_request_id.is_none()
            && let crate::protocol::ToolResultContent::Edit { diff, .. } = &mut result.content
        {
            self.record(diff);
        } else if let Some(diff) = result.changes.as_deref_mut() {
            // A shell command can change files before returning an error.
            self.record(diff);
        }
    }

    fn record(&mut self, file: &mut crate::diff::FileDiff) {
        use std::collections::btree_map::Entry;
        let entry = self.0.entry(file.path.clone());
        let repeated = matches!(entry, Entry::Occupied(_));
        let change = entry.or_default();
        change.push(file);
        file.net = repeated.then(|| change.stats());
        for extra in &mut file.additional_files {
            self.record(extra);
        }
    }
}

#[derive(Debug, Default)]
struct State {
    changes: RecordedChanges,
    sequence: u64,
    prefix: Vec<TranscriptItem>,
    usage: (u64, u64, Option<u64>),
    context: crate::server::context::ContextView,
    plan_revision: Option<u64>,
    todos: Option<Vec<crate::todo::TodoItem>>,
    goal: Option<Option<crate::goal::GoalRecord>>,
    replay: std::collections::VecDeque<(OrderedEvent, usize)>,
    replay_bytes: usize,
    followups: Option<Followups>,
    inspections: std::collections::BTreeMap<String, ToolInspection>,
    activity: Option<String>,
    draft: Option<Draft>,
    last_event: Option<std::time::Instant>,
}

/// The answer being written. Providers send a few characters at a time; one
/// event per screen refresh is enough and keeps the replay window long.
#[derive(Debug, Default)]
struct Draft {
    text: String,
    /// Bytes of `text` already published.
    sent: usize,
    published: Option<std::time::Instant>,
}

const DRAFT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(40);

#[derive(Debug)]
struct Followups {
    run: String,
    open: bool,
    messages: std::collections::BTreeMap<u64, crate::protocol::FollowUpMessage>,
}

impl State {
    fn emit(&mut self, events: &broadcast::Sender<OrderedEvent>, event: SessionEvent) {
        self.last_event = Some(std::time::Instant::now());
        self.sequence = self.sequence.saturating_add(1);
        let event = OrderedEvent {
            sequence: self.sequence,
            event,
        };
        let bytes = super::contract::event(&event.event).to_string().len();
        if bytes <= 8 * 1024 * 1024 {
            self.replay_bytes += bytes;
            self.replay.push_back((event.clone(), bytes));
        } else {
            self.replay.clear();
            self.replay_bytes = 0;
        }
        while self.replay.len() > 1000 || self.replay_bytes > 8 * 1024 * 1024 {
            if let Some((_, bytes)) = self.replay.pop_front() {
                self.replay_bytes -= bytes;
            }
        }
        // 256 live slots * 32 KiB bounds retained live payloads to 8 MiB.
        let live = if bytes > 32 * 1024 {
            OrderedEvent {
                sequence: event.sequence,
                event: SessionEvent::ResyncRequired,
            }
        } else {
            event
        };
        let _ = events.send(live);
    }
}

/// Synchronous recording and publication share one ordering fence. Receivers that
/// lag must resnapshot; this channel is not a durable event log.
#[derive(Debug)]
pub(crate) struct SessionSink {
    generation: uuid::Uuid,
    state: Mutex<State>,
    recorder: TranscriptRecorder,
    evidence: CompletionEvidenceCollector,
    events: broadcast::Sender<OrderedEvent>,
}

impl SessionSink {
    pub(crate) fn new(mut prefix: Vec<TranscriptItem>) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        Arc::new(Self {
            generation: uuid::Uuid::now_v7(),
            state: Mutex::new(State {
                changes: RecordedChanges::restore(&mut prefix),
                prefix,
                ..State::default()
            }),
            recorder: TranscriptRecorder::default(),
            evidence: CompletionEvidenceCollector::default(),
            events,
        })
    }

    pub(crate) fn generation(&self) -> uuid::Uuid {
        self.generation
    }

    #[cfg(unix)]
    /// Selection fence for a loaded runtime and its current published state.
    pub(crate) fn checkpoint_revision(&self) -> String {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        format!("{}:{}", self.generation, state.sequence)
    }

    #[cfg(unix)]
    /// Replace history under the publication fence, invalidating all replay
    /// before the restore and asking existing subscribers to resnapshot.
    pub(crate) fn rewound(&self, mut transcript: Vec<TranscriptItem>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.recorder.take();
        state.changes = RecordedChanges::restore(&mut transcript);
        state.prefix = transcript;
        state.followups = None;
        state.inspections.clear();
        state.activity = None;
        state.emit(&self.events, SessionEvent::ResyncRequired);
        // The boundary itself must never replay as an ordinary event frame.
        // Even a cursor immediately before it must obtain a fresh snapshot.
        state.replay.clear();
        state.replay_bytes = 0;
    }

    /// Compact live progress for the board, without materializing a transcript.
    pub(crate) fn activity(&self) -> (Option<String>, Option<u128>) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let quiet = state.last_event.map(|at| at.elapsed().as_millis());
        let task = state
            .todos
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|todo| todo.status == crate::todo::TodoStatus::InProgress)
            .map(|todo| {
                let mut text = todo.content.clone();
                crate::util::ansi::strip_terminal_controls_in_place(&mut text);
                crate::redact::redact_in_place(&mut text);
                text
            });
        let activity = match (&state.activity, task) {
            (Some(status), Some(task)) if *status != task => format!("{status} · {task}"),
            (Some(status), _) => status.clone(),
            (None, Some(task)) => task,
            (None, None) => return (None, quiet),
        };
        (Some(activity.chars().take(160).collect()), quiet)
    }

    /// Current-runtime references only. Archived records must never be rebound
    /// to a new registry that happens to reuse bg-1 or sub-1.
    pub(crate) fn inspection_references(&self) -> Vec<ToolInspection> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .inspections
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn inspection(&self, id: &InspectionId) -> Option<ToolInspection> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::protocol::inspection::find(&state.prefix, id)
            .cloned()
            .or_else(|| self.recorder.inspection(id))
    }

    pub(crate) fn inspection_updated(&self, captured: &ToolInspection) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !captured.id.belongs_to(self.generation) {
            return;
        }
        let recorded = self.recorder.inspection_updated(captured);
        if recorded {
            state.emit(
                &self.events,
                SessionEvent::InspectionUpdated(captured.reference()),
            );
        }
        // A poll may race the launch callback before the result is recorded.
        // Keep monitoring until the invocation actually exists in the recorder.
        if !recorded && self.recorder.inspection(&captured.id).is_none() {
            return;
        }
        if matches!(
            captured.state,
            InspectionState::Pending | InspectionState::Running
        ) {
            state
                .inspections
                .insert(captured.id.as_str().to_owned(), captured.reference());
        } else {
            state.inspections.remove(captured.id.as_str());
        }
    }

    pub(crate) fn forget_inspection_source(&self, id: &InspectionId) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .inspections
            .remove(id.as_str());
    }

    fn attach_inspection(&self, result: &mut ToolResult) {
        use crate::protocol::ToolResultContent;
        let (kind, task_id) = match &result.content {
            ToolResultContent::BackgroundTask { task_id, .. } => {
                (InspectionKind::BackgroundTask, task_id)
            }
            ToolResultContent::Subagent { subtask_id, .. } => {
                (InspectionKind::Subagent, subtask_id)
            }
            _ => return,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inspection = state
            .inspections
            .values()
            .find(|value| value.kind == kind && &value.task_id == task_id)
            .cloned()
            .unwrap_or_else(|| ToolInspection {
                id: InspectionId::new(self.generation),
                kind,
                task_id: task_id.clone(),
                state: InspectionState::Pending,
                sections: Vec::new(),
            });
        state
            .inspections
            .insert(inspection.id.as_str().to_owned(), inspection.reference());
        result.inspection = Some(Box::new(inspection));
    }

    fn record(&self, event: SessionEvent, record: impl FnOnce(&TranscriptRecorder)) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record(&self.recorder);
        // Final text, a new or abandoned attempt and the end of a run all
        // settle what the draft was about.
        if matches!(
            event,
            SessionEvent::AssistantDelta(_)
                | SessionEvent::AttemptStarted
                | SessionEvent::AttemptDiscarded
                | SessionEvent::Lifecycle { .. }
        ) {
            state.draft = None;
        }
        state.emit(&self.events, event);
    }

    /// Project existing stores; coalesced notifications carry full current values.
    pub(crate) fn domain_updated(
        &self,
        plan: &crate::plan::PlanDoc,
        todos: &[crate::todo::TodoItem],
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.plan_revision != Some(plan.revision) {
            state.plan_revision = Some(plan.revision);
            state.emit(&self.events, SessionEvent::Plan(Box::new(plan.clone())));
        }
        if state.todos.as_deref() != Some(todos) {
            state.todos = Some(todos.to_vec());
            state.emit(&self.events, SessionEvent::Todos(todos.to_vec()));
        }
    }

    pub(crate) fn goal_updated(&self, goal: Option<crate::goal::GoalRecord>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.goal.as_ref() != Some(&goal) {
            state.goal = Some(goal.clone());
            state.emit(&self.events, SessionEvent::Goal(goal));
        }
    }

    pub(crate) fn publish(&self, event: SessionEvent) {
        let terminal = matches!(&event, SessionEvent::Lifecycle {state,..} if state != "running");
        self.record(event, |recorder| {
            if terminal {
                recorder.attempt_finished();
            }
        });
    }

    /// Record a prompt and return its absolute pre-message checkpoint position.
    pub(crate) fn user_message(&self, text: &str) -> usize {
        self.record_input(SessionEvent::UserMessage(text.into()), |r| {
            r.user_message(text)
        })
    }

    pub(crate) fn review_message(
        &self,
        text: &str,
        run_id: &str,
        comments: Vec<crate::protocol::SentReview>,
    ) -> usize {
        self.record_input(
            SessionEvent::ReviewMessage {
                text: text.into(),
                run_id: run_id.into(),
                comments: comments.clone(),
            },
            |r| r.review_message(text, run_id, comments),
        )
    }

    fn record_input(&self, event: SessionEvent, record: impl FnOnce(&TranscriptRecorder)) -> usize {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let position = state.prefix.len() + self.recorder.checkpoint_position();
        record(&self.recorder);
        state.emit(&self.events, event);
        position
    }

    pub(crate) fn begin_followups(&self, run: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.followups = Some(Followups {
            run: run.into(),
            open: true,
            messages: Default::default(),
        });
    }

    /// Record an image prompt with the same checkpoint boundary as a text prompt.
    pub(crate) fn user_image_message(
        &self,
        text: &str,
        images: &[crate::protocol::ImageReference],
    ) -> usize {
        self.record_input(
            SessionEvent::UserImageMessage {
                text: text.into(),
                images: images.to_vec(),
            },
            |r| r.user_image_message(text, images),
        )
    }

    pub(crate) fn queued_image_bytes(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.followups.as_ref().map_or(0, |queue| {
            queue
                .messages
                .values()
                .filter(|message| message.state == crate::protocol::FollowUpState::Queued)
                .flat_map(|message| &message.images)
                .map(|image| image.byte_len)
                .sum()
        })
    }

    pub(crate) fn register_followup(
        &self,
        run: &str,
        id: u64,
        request: &str,
        text: &str,
        images: &[crate::protocol::ImageReference],
    ) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(queue) = state.followups.as_mut() else {
            return false;
        };
        if !queue.open || queue.run != run || queue.messages.len() >= 64 {
            return false;
        }
        let message = crate::protocol::FollowUpMessage {
            recovery: None,
            run_id: run.into(),
            request_id: request.into(),
            text: text.into(),
            images: images.to_vec(),
            state: crate::protocol::FollowUpState::Queued,
        };
        queue.messages.insert(id, message.clone());
        self.recorder.followup_message(message.clone());
        state.emit(&self.events, SessionEvent::FollowUpMessage(message));
        true
    }

    pub(crate) fn reject_followup(
        &self,
        run: &str,
        request: &str,
        text: &str,
        images: &[crate::protocol::ImageReference],
    ) {
        let message = crate::protocol::FollowUpMessage {
            recovery: None,
            run_id: run.into(),
            request_id: request.into(),
            text: text.into(),
            images: images.to_vec(),
            state: crate::protocol::FollowUpState::Interrupted,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(queue) = state.followups.as_mut().filter(|queue| queue.run == run) {
            for existing in queue
                .messages
                .values_mut()
                .filter(|m| m.request_id == request)
            {
                existing.state = message.state;
            }
        }
        self.recorder.followup_message(message.clone());
        state.emit(&self.events, SessionEvent::FollowUpMessage(message));
    }

    pub(crate) fn publish_followup_interruption(&self, run: &str, request: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let message = state
            .followups
            .as_ref()
            .filter(|queue| queue.run == run)
            .and_then(|queue| {
                queue
                    .messages
                    .values()
                    .find(|message| message.request_id == request)
            })
            .cloned();
        if let Some(message) = message {
            state.emit(&self.events, SessionEvent::FollowUpMessage(message));
        }
        state.emit(
            &self.events,
            SessionEvent::MessageDelivery {
                run_id: run.into(),
                request_id: request.into(),
                state: "interrupted".into(),
            },
        );
    }

    pub(crate) fn has_pending_followups(&self, run: &str) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.followups.as_ref().is_some_and(|q| {
            q.run == run
                && q.messages
                    .values()
                    .any(|message| message.state == crate::protocol::FollowUpState::Queued)
        })
    }

    pub(crate) fn close_followups(&self, run: &str) -> (Vec<String>, Vec<String>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(queue) = state.followups.as_mut().filter(|q| q.run == run) else {
            return (Vec::new(), Vec::new());
        };
        queue.open = false;
        let (delivered, pending): (Vec<_>, Vec<_>) = queue
            .messages
            .values_mut()
            .partition(|message| message.state == crate::protocol::FollowUpState::Delivered);
        for message in &pending {
            let mut message = (**message).clone();
            message.state = crate::protocol::FollowUpState::Interrupted;
            self.recorder.followup_message(message);
        }
        (
            delivered
                .into_iter()
                .map(|message| message.request_id.clone())
                .collect(),
            pending
                .into_iter()
                .map(|message| {
                    message.state = crate::protocol::FollowUpState::Interrupted;
                    message.request_id.clone()
                })
                .collect(),
        )
    }

    pub(crate) fn forget_followups(&self, run: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state
            .followups
            .as_ref()
            .is_some_and(|queue| queue.run == run)
        {
            state.followups = None;
        }
    }

    /// Snapshot and subscription are acquired under the publication fence.
    pub(crate) fn subscribe(
        &self,
    ) -> (u64, Vec<TranscriptItem>, broadcast::Receiver<OrderedEvent>) {
        let snapshot = self.subscribe_snapshot();
        (snapshot.watermark, snapshot.transcript, snapshot.events)
    }

    pub(crate) fn subscribe_snapshot(&self) -> Subscription {
        self.subscribe_window(|total| 0..total)
    }

    pub(crate) fn subscribe_window(
        &self,
        select: impl FnOnce(usize) -> std::ops::Range<usize>,
    ) -> Subscription {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = self.recorder.window(&state.prefix, select);
        let queued = state
            .followups
            .as_ref()
            .map(|queue| {
                queue
                    .messages
                    .values()
                    .filter(|message| message.state == crate::protocol::FollowUpState::Queued)
                    .map(|message| message.request_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        Subscription {
            watermark: state.sequence,
            transcript: window.rows,
            total: window.total,
            offset: window.offset,
            attempt_start: window.attempt_start,
            queued_followups: queued,
            status: state.activity.clone(),
            draft: state
                .draft
                .as_ref()
                .filter(|draft| draft.sent > 0)
                .map(|draft| draft.text[..draft.sent].to_owned()),
            events: self.events.subscribe(),
        }
    }

    /// Replay only through the subscription watermark; reject any missing interval.
    pub(crate) fn replay(&self, after: u64, through: u64) -> Option<Vec<OrderedEvent>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if after > through {
            return None;
        }
        let events: Vec<_> = state
            .replay
            .iter()
            .filter(|(e, _)| e.sequence > after && e.sequence <= through)
            .map(|(e, _)| e.clone())
            .collect();
        if events.len() as u64 != through - after {
            return None;
        }
        Some(events)
    }

    pub(crate) fn context_size(&self) -> ContextSize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ContextSize {
            used: state.context.used,
            limit: state.context.limit,
        }
    }

    /// The context window as of the last report, readable during a run.
    pub(crate) fn context(&self) -> crate::server::context::ContextView {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .context
            .clone()
    }
    pub(crate) fn usage(&self) -> (u64, u64, Option<u64>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage
    }

    pub(crate) fn transcript(&self) -> Vec<TranscriptItem> {
        self.subscribe().1
    }

    /// Publish canonical interruption evidence after the worker and children drain.
    pub(crate) fn settle_running_tools(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for mut activity in self.recorder.settle_running_tools() {
            if let Some(result) = activity.tool_result.take() {
                self.evidence.record_tool_report(&activity.id, &result);
                state.emit(
                    &self.events,
                    SessionEvent::ToolResult {
                        id: activity.id,
                        result,
                        timing: activity.timing,
                    },
                );
            }
        }
    }

    pub(crate) fn completion_evidence(&self) -> CompletionEvidenceSnapshot {
        self.evidence.snapshot()
    }

    pub(crate) fn completion(&self, report: &crate::completion_report::CompletionReport) {
        self.record(SessionEvent::Completion(Box::new(report.clone())), |r| {
            r.push(crate::protocol::TranscriptItem::CompletionReport(Box::new(
                report.clone(),
            )))
        });
    }
}

impl OutputSink for SessionSink {
    fn queued_user_message_sent(&self, id: u64, _text: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(queue) = state.followups.as_mut() else {
            return;
        };
        if !queue.open {
            return;
        }
        let Some(message) = queue.messages.get_mut(&id) else {
            return;
        };
        if message.state != crate::protocol::FollowUpState::Queued {
            return;
        }
        message.state = crate::protocol::FollowUpState::Delivered;
        let message = message.clone();
        let request = message.request_id.clone();
        let run = queue.run.clone();
        self.recorder.followup_message(message.clone());
        state.emit(&self.events, SessionEvent::FollowUpDelivered(message));
        state.emit(
            &self.events,
            SessionEvent::MessageDelivery {
                run_id: run,
                request_id: request,
                state: "delivered".into(),
            },
        );
    }
    fn completion_evidence(&self) -> Option<CompletionEvidenceSnapshot> {
        Some(self.evidence.snapshot())
    }
    fn begin_completion_run(&self) {
        self.evidence.begin_run();
    }
    fn assistant_draft(&self, text: &str) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let draft = state.draft.get_or_insert_default();
        draft.text.push_str(text);
        if draft.text.trim().is_empty()
            || draft
                .published
                .is_some_and(|at| at.elapsed() < DRAFT_INTERVAL)
        {
            return;
        }
        let more = draft.text[draft.sent..].to_owned();
        draft.sent = draft.text.len();
        draft.published = Some(std::time::Instant::now());
        state.emit(&self.events, SessionEvent::AssistantDraft(more));
    }
    fn assistant_draft_withdrawn(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.draft.take().is_some_and(|draft| draft.sent > 0) {
            state.emit(&self.events, SessionEvent::AssistantDraftWithdrawn);
        }
    }
    fn assistant_delta(&self, text: &str) {
        self.record(SessionEvent::AssistantDelta(text.into()), |r| {
            r.assistant_delta(text)
        });
    }
    fn assistant_done(&self) {
        self.record(
            SessionEvent::AssistantDone,
            TranscriptRecorder::assistant_done,
        );
    }
    /// Agent progress lines ("Calling model", "Running bash") are transient
    /// status, as in the TUI and headless surfaces: published live, never
    /// recorded as model reasoning or persisted into the transcript.
    fn thinking(&self, text: &str) {
        let mut activity = text.to_owned();
        crate::util::ansi::strip_terminal_controls_in_place(&mut activity);
        crate::redact::redact_in_place(&mut activity);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.activity = Some(activity.chars().take(160).collect());
        state.emit(&self.events, SessionEvent::Status(text.into()));
    }
    fn context_updated(&self, report: crate::agent::ContextReport) {
        let usage = (
            report.session_prompt_tokens,
            report.session_completion_tokens,
            report.session_cost_micros,
        );
        let context = crate::server::context::ContextView::from_report(&report);
        let size = ContextSize {
            used: context.used,
            limit: context.limit,
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.usage = usage;
        state.context = context;
        state.emit(
            &self.events,
            SessionEvent::Usage {
                prompt_tokens: usage.0,
                completion_tokens: usage.1,
                cost_micros: usage.2,
                context: size,
            },
        );
    }
    fn tool_output(&self, id: &str, output: &str) {
        self.record(
            SessionEvent::ToolOutput {
                id: id.into(),
                text: output.into(),
            },
            |r| {
                r.tool_result(
                    id,
                    ToolResult::legacy(output.into(), ToolExecutionStatus::Started),
                );
            },
        );
    }
    fn reasoning_delta(&self, text: &str) {
        self.record(SessionEvent::ReasoningDelta(text.into()), |r| {
            r.reasoning_delta(text)
        });
    }
    fn attempt_started(&self) {
        self.record(
            SessionEvent::AttemptStarted,
            TranscriptRecorder::attempt_started,
        );
    }
    fn attempt_discarded(&self) {
        self.record(
            SessionEvent::AttemptDiscarded,
            TranscriptRecorder::attempt_discarded,
        );
    }
    fn tool_started(&self, id: &str, name: &str, arguments: &str) {
        self.evidence.record_tool_started(id, name, arguments);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let timing = self.recorder.tool_started(id, name, arguments);
        state.emit(
            &self.events,
            SessionEvent::ToolStarted {
                call: ToolCallStart {
                    id: id.into(),
                    name: name.into(),
                    arguments: arguments.into(),
                },
                timing,
            },
        );
    }
    fn tool_calls_started(&self, calls: &[ToolCallStart]) {
        for call in calls {
            self.tool_started(&call.id, &call.name, &call.arguments);
        }
    }
    fn tool_result(&self, id: &str, mut result: ToolResult) {
        self.attach_inspection(&mut result);
        self.evidence.record_tool_report(id, &result);
        if let Some(changes) = &result.changes {
            self.evidence.record_command_changes(changes);
        }
        // Record and publish the same timing under the subscription fence, so
        // reconnecting cannot change the duration the UI already displayed.
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.changes.result(&mut result);
        let timing = self.recorder.tool_result(id, result.clone());
        state.emit(
            &self.events,
            SessionEvent::ToolResult {
                id: id.into(),
                result: Box::new(result),
                timing,
            },
        );
    }
    fn tool_finished(&self, id: &str, result: &str, status: ToolExecutionStatus) {
        self.tool_result(id, ToolResult::legacy(result.into(), status));
    }
    fn tool_finished_with_diff(
        &self,
        id: &str,
        summary: &str,
        status: ToolExecutionStatus,
        diff: crate::diff::FileDiff,
    ) {
        let mut result = ToolResult::legacy(summary.into(), status);
        result.content = crate::protocol::ToolResultContent::Edit {
            summary: summary.into(),
            diff: Box::new(diff),
        };
        self.tool_result(id, result);
    }
    fn workspace_changed(&self, paths: &[String], intent: &str) {
        self.evidence.record_workspace_changes(paths, intent);
    }
    fn status(&self, message: &str) {
        let mut message = message.to_owned();
        crate::util::ansi::strip_terminal_controls_in_place(&mut message);
        crate::redact::redact_in_place(&mut message);
        self.record(SessionEvent::Notice(message.clone()), |r| {
            r.notice(&message)
        });
    }
    fn transient_status(&self, message: &str) {
        self.thinking(message);
    }
    fn error(&self, message: &str) {
        self.record(SessionEvent::Error(message.into()), |r| {
            r.push(TranscriptItem::Error {
                error: crate::protocol::TranscriptError {
                    title: "Execution failed".into(),
                    detail: message.into(),
                },
            })
        });
    }
}
