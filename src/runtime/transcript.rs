use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::time::Instant;

use crate::diff::FileDiff;
use crate::protocol::{ToolActivity, ToolCallTiming, ToolStatus, TranscriptItem};

/// One coherent range in the combined saved and in-flight transcript.
#[derive(Debug)]
pub(crate) struct TranscriptWindow {
    pub(crate) rows: Vec<TranscriptItem>,
    pub(crate) offset: usize,
    pub(crate) total: usize,
    pub(crate) attempt_start: Option<usize>,
}

#[derive(Debug, Default)]
pub(crate) struct TranscriptRecorder {
    inner: StdMutex<TranscriptRecorderState>,
}

impl TranscriptRecorder {
    /// Update delivery evidence in place without adding model-visible input.
    pub(crate) fn followup_message(&self, message: crate::protocol::FollowUpMessage) {
        self.with_state(|state| {
            state.flush_text_buffers();
            if let Some(TranscriptItem::FollowUpMessage(existing)) = state.items.iter_mut().rev().find(|item| {
                matches!(item, TranscriptItem::FollowUpMessage(existing) if existing.run_id == message.run_id && existing.request_id == message.request_id)
            }) {
                *existing = message;
            } else {
                state.items.push(TranscriptItem::FollowUpMessage(message));
            }
        });
    }

    pub(crate) fn user_message(&self, text: &str) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.items.push(TranscriptItem::UserMessage {
                text: text.to_string(),
            });
        });
    }

    pub(crate) fn review_message(
        &self,
        text: &str,
        run_id: &str,
        comments: Vec<crate::protocol::SentReview>,
    ) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.items.push(TranscriptItem::ReviewMessage {
                text: text.into(),
                run_id: run_id.into(),
                comments,
            });
        });
    }

    pub(crate) fn user_image_message(
        &self,
        text: &str,
        images: &[crate::protocol::ImageReference],
    ) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.items.push(TranscriptItem::UserImageMessage {
                text: text.into(),
                images: images.to_vec(),
            });
        });
    }

    pub(crate) fn assistant_delta(&self, text: &str) {
        self.with_state(|state| {
            state.flush_reasoning();
            state.assistant.push_str(text);
        });
    }

    pub(crate) fn assistant_done(&self) {
        self.with_state(TranscriptRecorderState::flush_assistant);
    }

    pub(crate) fn reasoning_delta(&self, text: &str) {
        self.with_state(|state| {
            state.flush_assistant();
            state.reasoning.push_str(text);
        });
    }

    pub(crate) fn notice(&self, text: &str) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.items.push(TranscriptItem::CommandOutput {
                kind: crate::protocol::CommandOutputKind::Status,
                text: text.to_string(),
            });
        });
    }

    /// Commit earlier buffers and remember the current attempt's item boundary.
    pub(crate) fn attempt_started(&self) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.attempt_floor = Some(state.items.len());
        });
    }

    /// A terminal run cannot retract any previous attempt's text.
    pub(crate) fn attempt_finished(&self) {
        self.with_state(|state| state.attempt_floor = None);
    }

    /// Retract this attempt's text, including text already flushed by a delta
    /// of another kind. Preserve earlier attempts and non-text evidence.
    pub(crate) fn attempt_discarded(&self) {
        self.with_state(|state| {
            if let Some(floor) = state.attempt_floor.take() {
                state.assistant.clear();
                state.reasoning.clear();
                let mut index = 0;
                state.items.retain(|item| {
                    let keep = index < floor
                        || !matches!(
                            item,
                            TranscriptItem::AssistantMessage { .. }
                                | TranscriptItem::ReasoningSummary { .. }
                        );
                    index += 1;
                    keep
                });
                state.reindex_tools();
            }
        });
    }

    pub(crate) fn tool_started(&self, id: &str, name: &str, arguments: &str) -> ToolCallTiming {
        let mut timing = ToolCallTiming::default();
        self.with_state(|state| {
            state.flush_text_buffers();
            state.starts.insert(id.to_string(), Instant::now());
            let activity =
                ToolActivity::new(id.to_string(), name.to_string(), arguments.to_string());
            timing = activity.timing;
            state.push(TranscriptItem::ToolActivity(activity));
        });
        timing
    }

    #[cfg(test)]
    pub(crate) fn tool_finished(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff: Option<FileDiff>,
    ) {
        self.tool_finished_at(id, result, status, diff, crate::util::time::now_ms());
    }

    pub(crate) fn tool_finished_at(
        &self,
        id: &str,
        result: &str,
        status: crate::output::ToolExecutionStatus,
        diff: Option<FileDiff>,
        finished_at_ms: i64,
    ) {
        self.with_state(|state| {
            finish_recorded_tool(state, id, result, status, diff, finished_at_ms)
        });
    }

    /// Record the result and return its exact stored chronology under one lock.
    pub(crate) fn tool_result(
        &self,
        id: &str,
        mut result: crate::protocol::ToolResult,
    ) -> ToolCallTiming {
        let mut timing = ToolCallTiming::default();
        self.with_state(|state| {
            // A detached worker can finish before its launch is delivered.
            // As in the TUI, only recover identifiers from the late callback.
            if result.status == crate::output::ToolExecutionStatus::Started
                && let Some(activity) = state.tool_mut(id)
                && activity.status != ToolStatus::Running
            {
                if let Some(terminal) = &mut activity.tool_result {
                    terminal.inherit_identifiers(Some(&result));
                }
                timing = activity.timing;
                return;
            }
            // These calls have returned successfully; their detached work or
            // registered wait has its own lifecycle. Commit the launch here so
            // later conversation cannot overtake it when the recorder drains.
            let launched = result.status == crate::output::ToolExecutionStatus::Started
                && matches!(
                    result.content,
                    crate::protocol::ToolResultContent::BackgroundTask { .. }
                        | crate::protocol::ToolResultContent::Subagent { .. }
                        | crate::protocol::ToolResultContent::Wait { .. }
                );
            // Completion and its full payload are one atomic recorder update:
            // a concurrent drain must never observe a preview-only result.
            if result.status != crate::output::ToolExecutionStatus::Started || launched {
                finish_recorded_tool(
                    state,
                    id,
                    &result.preview,
                    if launched {
                        crate::output::ToolExecutionStatus::Succeeded
                    } else {
                        result.status
                    },
                    result.diff().cloned(),
                    crate::util::time::now_ms(),
                );
            }
            if let Some(activity) = state.tool_mut(id) {
                timing = activity.timing;
                result.inherit_identifiers(activity.tool_result.as_deref());
                activity.tool_result = Some(Box::new(result));
            }
        });
        timing
    }

    pub(crate) fn push(&self, item: TranscriptItem) {
        self.with_state(|state| {
            state.flush_text_buffers();
            state.push(item);
        });
    }

    /// Read evidence by its invocation reference, never by a reused provider id.
    pub(crate) fn inspection(
        &self,
        id: &crate::protocol::inspection::InspectionId,
    ) -> Option<crate::protocol::inspection::ToolInspection> {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::protocol::inspection::find(&state.items, id).cloned()
    }

    pub(crate) fn inspection_updated(
        &self,
        value: &crate::protocol::inspection::ToolInspection,
    ) -> bool {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::protocol::inspection::update(&mut state.items, value)
    }

    /// Non-destructive view, including in-flight text and tools, for reconnects.
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Vec<TranscriptItem> {
        self.snapshot_with_attempt().0
    }

    /// Read rows and their current provider-attempt boundary under one lock.
    pub(crate) fn snapshot_with_attempt(&self) -> (Vec<TranscriptItem>, Option<usize>) {
        let window = self.window(&[], |total| 0..total);
        (window.rows, window.attempt_start)
    }

    /// Compute absolute offsets while the pending text and attempt floor are
    /// stable. Clone only the rows requested, including any partial responses.
    pub(crate) fn window(
        &self,
        prefix: &[TranscriptItem],
        select: impl FnOnce(usize) -> std::ops::Range<usize>,
    ) -> TranscriptWindow {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let assistant = prefix.len() + state.items.len();
        let reasoning = assistant + usize::from(!state.assistant.is_empty());
        let total = reasoning + usize::from(!state.reasoning.is_empty());
        let range = select(total);
        let mut rows: Vec<_> = prefix
            .iter()
            .chain(&state.items)
            .skip(range.start)
            .take(range.len())
            .cloned()
            .collect();
        if reasoning > assistant && range.contains(&assistant) {
            rows.push(TranscriptItem::AssistantMessage {
                text: state.assistant.clone(),
            });
        }
        if total > reasoning && range.contains(&reasoning) {
            rows.push(TranscriptItem::ReasoningSummary {
                text: state.reasoning.clone(),
            });
        }
        TranscriptWindow {
            rows,
            offset: range.start,
            total,
            attempt_start: state.attempt_floor.map(|floor| prefix.len() + floor),
        }
    }

    /// Commit pending text and return the row boundary without cloning history.
    pub(crate) fn checkpoint_position(&self) -> usize {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.flush_text_buffers();
        state.items.len()
    }

    /// Called only after execution has drained; updates the canonical rows once.
    pub(crate) fn settle_running_tools(&self) -> Vec<ToolActivity> {
        let mut settled = Vec::new();
        self.with_state(|state| {
            settled = state
                .settle_running_tools()
                .into_iter()
                .filter_map(|index| match &state.items[index] {
                    TranscriptItem::ToolActivity(activity) => Some(activity.clone()),
                    _ => None,
                })
                .collect();
        });
        settled
    }

    pub(crate) fn take(&self) -> Vec<TranscriptItem> {
        self.inner
            .lock()
            .map(|mut state| state.take())
            .unwrap_or_default()
    }

    fn with_state(&self, f: impl FnOnce(&mut TranscriptRecorderState)) {
        if let Ok(mut state) = self.inner.lock() {
            f(&mut state);
        }
    }
}

fn finish_recorded_tool(
    state: &mut TranscriptRecorderState,
    id: &str,
    result: &str,
    status: crate::output::ToolExecutionStatus,
    diff: Option<FileDiff>,
    finished_at_ms: i64,
) {
    state.flush_text_buffers();
    let duration_ms = state
        .starts
        .remove(id)
        .map(|start| start.elapsed().as_millis().min(i64::MAX as u128) as i64);
    if let Some(activity) = state.tool_mut(id) {
        activity.timing.legacy_duration_ms = activity.timing.legacy_duration_ms.or(duration_ms);
        finish_tool_activity(activity, result, status, diff, finished_at_ms);
    } else {
        let mut activity = ToolActivity::new(id.to_string(), "tool".to_string(), String::new());
        // A terminal result without a start callback has no measured duration.
        activity.timing.started_at_ms = None;
        finish_tool_activity(&mut activity, result, status, diff, finished_at_ms);
        state.push(TranscriptItem::ToolActivity(activity));
    }
}

fn finish_tool_activity(
    activity: &mut ToolActivity,
    result: &str,
    status: crate::output::ToolExecutionStatus,
    diff: Option<FileDiff>,
    finished_at_ms: i64,
) {
    activity.status = ToolStatus::from_execution_status(status);
    activity.result = Some(result.to_string());
    let mut typed = crate::protocol::ToolResult::legacy(result.to_string(), status);
    typed.inherit_identifiers(activity.tool_result.as_deref());
    if let Some(diff) = &diff {
        typed.content = crate::protocol::ToolResultContent::Edit {
            summary: result.to_string(),
            diff: Box::new(diff.clone()),
        };
    }
    activity.tool_result = Some(Box::new(typed));
    activity.diff = diff.map(Box::new);
    activity.timing.finish(finished_at_ms);
}

#[derive(Debug, Default)]
struct TranscriptRecorderState {
    items: Vec<TranscriptItem>,
    assistant: String,
    reasoning: String,
    /// Items before this floor belong to previous, committed attempts.
    attempt_floor: Option<usize>,
    /// Latest invocation of each call id; rows themselves never move on finish.
    tool_indices: HashMap<String, usize>,
    // Runtime clocks stay in the recorder, never in durable entries.
    starts: HashMap<String, Instant>,
}

impl TranscriptRecorderState {
    fn push(&mut self, item: TranscriptItem) {
        if matches!(item, TranscriptItem::CompletionReport(_)) {
            self.attempt_floor = None;
        }
        if let TranscriptItem::ToolActivity(activity) = &item {
            self.tool_indices
                .insert(activity.id.clone(), self.items.len());
        }
        self.items.push(item);
    }

    fn reindex_tools(&mut self) {
        self.tool_indices.clear();
        for (index, item) in self.items.iter().enumerate() {
            if let TranscriptItem::ToolActivity(activity) = item {
                self.tool_indices.insert(activity.id.clone(), index);
            }
        }
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut ToolActivity> {
        let index = *self.tool_indices.get(id)?;
        match self.items.get_mut(index) {
            Some(TranscriptItem::ToolActivity(activity)) => Some(activity),
            _ => None,
        }
    }

    fn flush_text_buffers(&mut self) {
        self.flush_assistant();
        self.flush_reasoning();
    }

    fn flush_assistant(&mut self) {
        if !self.assistant.trim().is_empty() {
            self.items.push(TranscriptItem::AssistantMessage {
                text: std::mem::take(&mut self.assistant),
            });
        } else {
            self.assistant.clear();
        }
    }

    fn flush_reasoning(&mut self) {
        if !self.reasoning.trim().is_empty() {
            self.items.push(TranscriptItem::ReasoningSummary {
                text: std::mem::take(&mut self.reasoning),
            });
        } else {
            self.reasoning.clear();
        }
    }

    fn settle_running_tools(&mut self) -> Vec<usize> {
        let finished_at_ms = crate::util::time::now_ms();
        let mut settled = Vec::new();
        for (index, item) in self.items.iter_mut().enumerate() {
            let TranscriptItem::ToolActivity(activity) = item else {
                continue;
            };
            if !activity.interrupt_if_running() {
                continue;
            }
            // A reused id cannot borrow another invocation's monotonic clock.
            if self.tool_indices.get(&activity.id) == Some(&index) {
                activity.timing.legacy_duration_ms =
                    activity.timing.legacy_duration_ms.or_else(|| {
                        self.starts
                            .remove(&activity.id)
                            .map(|start| start.elapsed().as_millis().min(i64::MAX as u128) as i64)
                    });
            }
            activity.timing.finish(finished_at_ms);
            settled.push(index);
        }
        self.starts.clear();
        settled
    }

    fn take(&mut self) -> Vec<TranscriptItem> {
        self.flush_text_buffers();
        self.settle_running_tools();
        self.tool_indices.clear();
        self.attempt_floor = None;
        std::mem::take(&mut self.items)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_position_tracks_canonical_rows_after_a_discarded_attempt() {
        let recorder = TranscriptRecorder::default();
        recorder.user_message("Before retry");
        recorder.attempt_started();
        recorder.reasoning_delta("Discarded reasoning");
        recorder.assistant_delta("Discarded answer");
        recorder.attempt_discarded();
        recorder.reasoning_delta("Kept reasoning");
        recorder.assistant_delta("Kept answer");
        assert_eq!(recorder.checkpoint_position(), 3);
        recorder.assistant_delta(" \n ");
        assert_eq!(recorder.checkpoint_position(), 3);
        assert_eq!(recorder.snapshot().len(), 3);
    }

    #[test]
    fn tools_keep_start_order_across_snapshots_followups_and_reverse_completion() {
        use crate::protocol::{FollowUpMessage, FollowUpState, ToolExecutionStatus};
        let recorder = TranscriptRecorder::default();
        recorder.assistant_delta("Before tools");
        let started = recorder.tool_started("z", "bash", "{}");
        recorder.followup_message(FollowUpMessage {
            recovery: None,
            run_id: "run".into(),
            request_id: "followup".into(),
            text: "Next step".into(),
            images: Vec::new(),
            state: FollowUpState::Queued,
        });
        recorder.tool_started("a", "read", "{}");
        let snapshot = recorder.snapshot();
        assert!(
            matches!(&snapshot[1], TranscriptItem::ToolActivity(tool) if tool.id == "z" && tool.timing == started)
        );
        assert!(matches!(&snapshot[2], TranscriptItem::FollowUpMessage(_)));
        assert!(matches!(&snapshot[3], TranscriptItem::ToolActivity(tool) if tool.id == "a"));
        recorder.tool_finished("a", "second", ToolExecutionStatus::Succeeded, None);
        recorder.tool_finished("z", "first", ToolExecutionStatus::Succeeded, None);
        let finished = recorder.snapshot();
        assert!(
            matches!(&finished[1], TranscriptItem::ToolActivity(tool) if tool.id == "z" && tool.result.as_deref() == Some("first"))
        );
        assert!(matches!(&finished[2], TranscriptItem::FollowUpMessage(_)));
        assert!(matches!(&finished[3], TranscriptItem::ToolActivity(tool) if tool.id == "a"));
        assert_eq!(
            serde_json::to_value(recorder.take()).unwrap(),
            serde_json::to_value(finished).unwrap()
        );
    }

    #[test]
    fn discarded_text_and_reused_ids_do_not_redirect_tool_results() {
        use crate::protocol::ToolExecutionStatus;
        let recorder = TranscriptRecorder::default();
        recorder.tool_started("same", "read", r#"{"path":"old"}"#);
        recorder.tool_finished("same", "old result", ToolExecutionStatus::Succeeded, None);
        let old = serde_json::to_value(&recorder.snapshot()[0]).unwrap();
        recorder.attempt_started();
        recorder.assistant_delta("discard this text");
        recorder.tool_started("same", "read", r#"{"path":"new"}"#);
        recorder.attempt_discarded();
        recorder.tool_finished("same", "new result", ToolExecutionStatus::Failed, None);
        let items = recorder.take();
        assert_eq!(items.len(), 2);
        assert_eq!(serde_json::to_value(&items[0]).unwrap(), old);
        assert!(
            matches!(&items[1], TranscriptItem::ToolActivity(tool) if tool.result.as_deref() == Some("new result") && tool.status == ToolStatus::Failed)
        );
    }

    #[test]
    fn settlement_preserves_partial_payload_and_publishes_only_once() {
        use crate::protocol::{ToolExecutionStatus, ToolResultContent};
        let recorder = TranscriptRecorder::default();
        recorder.tool_started("pending", "bash", "{}");
        let mut partial = crate::protocol::tests::results()
            .into_iter()
            .find(|result| matches!(result.content, ToolResultContent::Command { .. }))
            .unwrap();
        partial.status = ToolExecutionStatus::Started;
        partial.background_task_id = Some("invocation-owned-task".into());
        let content = serde_json::to_value(&partial.content).unwrap();
        recorder.tool_result("pending", partial);
        recorder.tool_started("finished", "read", "{}");
        recorder.tool_finished("finished", "ok", ToolExecutionStatus::Succeeded, None);
        let settled = recorder.settle_running_tools();
        assert_eq!(settled.len(), 1);
        let activity = &settled[0];
        assert_eq!(activity.status, ToolStatus::Interrupted);
        assert!(activity.timing.started_at_ms.is_some());
        assert!(activity.timing.finished_at_ms.is_some());
        assert!(activity.timing.legacy_duration_ms.is_some());
        let result = activity.tool_result.as_ref().unwrap();
        assert_eq!(result.status, ToolExecutionStatus::Interrupted);
        assert_eq!(
            result.background_task_id.as_deref(),
            Some("invocation-owned-task")
        );
        assert_eq!(serde_json::to_value(&result.content).unwrap(), content);
        assert!(recorder.settle_running_tools().is_empty());
        let snapshot = serde_json::to_value(recorder.snapshot()).unwrap();
        assert_eq!(serde_json::to_value(recorder.take()).unwrap(), snapshot);
    }

    #[test]
    fn detached_launches_and_waits_keep_their_order_and_typed_content_on_drain() {
        use crate::protocol::{ToolExecutionStatus, ToolResult, ToolResultContent};
        for content in [
            ToolResultContent::BackgroundTask {
                task_id: "bg-1".into(),
                message: "Started command".into(),
            },
            ToolResultContent::Subagent {
                subtask_id: "sub-1".into(),
                message: "Started agent".into(),
            },
            ToolResultContent::Wait {
                message: "Waiting for bg-1".into(),
            },
        ] {
            let recorder = TranscriptRecorder::default();
            recorder.user_message("Start work");
            recorder.tool_started("launch", "test", "{}");
            let mut result = ToolResult::legacy("Started".into(), ToolExecutionStatus::Started);
            result.content = content;
            let kind = serde_json::to_value(&result.content).unwrap()["type"].clone();
            recorder.tool_result("launch", result);
            // Late preview callbacks must not erase the structured launch.
            recorder.tool_result(
                "launch",
                ToolResult::legacy("late output".into(), ToolExecutionStatus::Started),
            );
            recorder.assistant_delta("Final reply");
            recorder.assistant_done();
            let items = recorder.take();
            assert_eq!(items.len(), 3);
            let TranscriptItem::ToolActivity(activity) = &items[1] else {
                panic!("launch moved after the final reply");
            };
            assert_eq!(activity.status, ToolStatus::Succeeded);
            assert_eq!(
                serde_json::to_value(&activity.tool_result).unwrap()["content"]["type"],
                kind
            );
            assert!(
                matches!(&items[2], TranscriptItem::AssistantMessage { text } if text == "Final reply")
            );
        }
    }

    #[test]
    fn recorder_buffers_assistant_message() {
        let recorder = TranscriptRecorder::default();

        recorder.user_message("hello");
        recorder.assistant_delta("hi");
        recorder.assistant_delta(" there");
        recorder.assistant_done();

        let items = recorder.take();
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[0], TranscriptItem::UserMessage { text } if text == "hello"));
        assert!(
            matches!(&items[1], TranscriptItem::AssistantMessage { text } if text == "hi there")
        );
    }

    #[test]
    fn recorder_retracts_discarded_attempt_reasoning() {
        let recorder = TranscriptRecorder::default();

        recorder.attempt_started();
        recorder.reasoning_delta("committed thought");
        // The first attempt succeeded; its reasoning still sits in the buffer
        // waiting for a flush boundary when the next attempt begins.
        recorder.attempt_started();
        recorder.reasoning_delta("doomed thought");
        recorder.attempt_discarded();

        let items = recorder.take();
        assert_eq!(items.len(), 1);
        assert!(
            matches!(&items[0], TranscriptItem::ReasoningSummary { text } if text == "committed thought")
        );
    }

    #[test]
    fn result_without_a_start_keeps_its_duration_unknown() {
        let recorder = TranscriptRecorder::default();
        let timing = recorder.tool_result(
            "orphan",
            crate::protocol::ToolResult::legacy(
                "command returned".into(),
                crate::output::ToolExecutionStatus::Failed,
            ),
        );
        assert_eq!(timing.started_at_ms, None);
        assert_eq!(timing.legacy_duration_ms, None);
        assert!(timing.finished_at_ms.is_some());
        let TranscriptItem::ToolActivity(activity) = &recorder.take()[0] else {
            panic!("expected a recorded result")
        };
        assert_eq!(activity.timing, timing);
    }

    #[test]
    fn recorder_records_tool_result() {
        let recorder = TranscriptRecorder::default();

        recorder.tool_started("call-1", "read", r#"{"path":"README.md"}"#);
        recorder.tool_finished_at(
            "call-1",
            "ok",
            crate::output::ToolExecutionStatus::Succeeded,
            None,
            1_700_000_000_025,
        );

        let items = recorder.take();
        assert_eq!(items.len(), 1);
        let TranscriptItem::ToolActivity(activity) = &items[0] else {
            panic!("expected tool activity");
        };
        assert_eq!(activity.id, "call-1");
        assert_eq!(activity.name, "read");
        assert_eq!(activity.status, ToolStatus::Succeeded);
        assert_eq!(activity.result.as_deref(), Some("ok"));
        assert_eq!(activity.timing.finished_at_ms, Some(1_700_000_000_025));
    }

    #[test]
    fn typed_completion_and_drain_are_atomic() {
        use std::sync::{Arc, Barrier};
        let recorder = Arc::new(TranscriptRecorder::default());
        let barrier = Arc::new(Barrier::new(2));
        let writer = Arc::clone(&recorder);
        let writer_barrier = Arc::clone(&barrier);
        let result = crate::protocol::tests::results().remove(3);
        let expected = serde_json::to_value(&result).unwrap();
        let worker = std::thread::spawn(move || {
            writer_barrier.wait();
            for index in 0..100 {
                writer.tool_result(&format!("image-{index}"), result.clone());
            }
        });
        barrier.wait();
        let mut entries = Vec::new();
        while !worker.is_finished() {
            entries.extend(recorder.take());
            std::thread::yield_now();
        }
        worker.join().unwrap();
        entries.extend(recorder.take());
        assert_eq!(entries.len(), 100);
        for entry in entries {
            let TranscriptItem::ToolActivity(activity) = entry else {
                panic!("expected tool")
            };
            assert_eq!(
                serde_json::to_value(activity.tool_result.unwrap()).unwrap(),
                expected
            );
            assert_eq!(activity.status, ToolStatus::Succeeded);
        }
    }

    #[test]
    fn recorder_preserves_interrupted_tool_status() {
        let recorder = TranscriptRecorder::default();

        recorder.tool_started("self-review-1", "agent", r#"{"agent":"self-review"}"#);
        recorder.tool_finished(
            "self-review-1",
            "parent interrupted reviewer",
            crate::output::ToolExecutionStatus::Interrupted,
            None,
        );

        let items = recorder.take();
        assert!(matches!(&items[0], TranscriptItem::ToolActivity(activity)
            if activity.status == ToolStatus::Interrupted
                && activity.result.as_deref() == Some("parent interrupted reviewer")));
    }

    #[test]
    fn recorder_updates_duplicate_tool_finish_in_place() {
        let recorder = TranscriptRecorder::default();

        recorder.tool_started("call-1", "read", r#"{"path":"README.md"}"#);
        recorder.tool_finished(
            "call-1",
            "full output",
            crate::output::ToolExecutionStatus::Succeeded,
            None,
        );
        recorder.tool_finished(
            "call-1",
            "reused previous read",
            crate::output::ToolExecutionStatus::Succeeded,
            None,
        );

        let items = recorder.take();
        assert_eq!(items.len(), 1);
        let TranscriptItem::ToolActivity(activity) = &items[0] else {
            panic!("expected tool activity");
        };
        assert_eq!(activity.id, "call-1");
        assert_eq!(activity.name, "read");
        assert_eq!(activity.result.as_deref(), Some("reused previous read"));
    }

    #[test]
    fn recorder_marks_drained_running_tools_interrupted() {
        let recorder = TranscriptRecorder::default();

        recorder.tool_started("call-1", "bash", r#"{"command":"sleep 30"}"#);

        let items = recorder.take();
        assert_eq!(items.len(), 1);
        let TranscriptItem::ToolActivity(activity) = &items[0] else {
            panic!("expected tool activity");
        };
        assert_eq!(activity.status, ToolStatus::Interrupted);
        assert_eq!(
            activity.result.as_deref(),
            Some("Interrupted before completion")
        );
        assert!(activity.timing.finished_at_ms.is_some());
    }
}
