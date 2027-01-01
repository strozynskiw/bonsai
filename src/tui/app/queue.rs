use super::{AppState, CompletionState, ComposerContent, TranscriptItem};
use crate::agent::AgentMode;
use crate::storage::SessionId;
use crate::tui::pickers::ModelSelection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// How a busy-state composer message reaches the agent.
pub enum FollowUpDelivery {
    /// Replace the active foreground turn and open the next one immediately.
    Steer,
    /// Deliver at the next model boundary, or in a new run if this one ends first.
    Queue,
    /// Nothing running can take it, so it opens the next turn.
    NextTurn,
}

impl FollowUpDelivery {
    pub(crate) fn pending_label(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queued · next step",
            Self::NextTurn => "queued · next turn",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedInput {
    pub id: u64,
    /// Placeholder text shown in the transcript's queued row.
    pub text: String,
    /// Full composer snapshot (buffer + chip payloads) so a withdraw can
    /// restore the exact draft, chips included.
    pub content: ComposerContent,
    pub mode: AgentMode,
    pub delivery: FollowUpDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredCommand {
    pub id: u64,
    pub input: String,
    pub label: String,
    pub payload: DeferredCommandPayload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeferredCommandPayload {
    SlashCommand,
    ModelSelection(ModelSelection),
}

impl AppState {
    pub(crate) fn set_session_identity(
        &mut self,
        session_id: SessionId,
        name: impl Into<String>,
        summary: impl Into<String>,
    ) {
        if self.session.id.is_some_and(|id| id != session_id) {
            self.repair = None;
            self.activity.checks.clear();
            self.modal_ui.last_patch = None;
            self.modal_ui.review_drafts = Default::default();
        }
        self.session.id = Some(session_id);
        self.notices.session_toast = None;
        self.composer.recovery = None;
        self.activity.submitted_recovery = None;
        self.activity.rejected_recovery = None;
        self.activity.pending_title = None;
        self.activity.incomplete = None;
        self.activity.last_incomplete_line = None;
        self.activity.submitted = None;
        self.activity.rejected = None;
        self.queue.cancelled_followups.clear();
        self.session_goal = None;
        self.activity.goal_elapsed = std::time::Duration::ZERO;
        // A newly adopted session has not completed a run in this process yet.
        // AgentFinished replaces this with the typed run outcome.
        self.session.status = crate::storage::SessionStatus::Active;
        self.session.terminal_reason = None;
        self.session.name = name.into();
        self.session.summary = summary.into();
    }

    pub(crate) fn clear_session_identity(&mut self) {
        self.repair = None;
        self.notices.session_toast = None;
        self.composer.recovery = None;
        self.activity.submitted_recovery = None;
        self.activity.rejected_recovery = None;
        self.activity.pending_title = None;
        self.activity.incomplete = None;
        self.activity.last_incomplete_line = None;
        self.activity.submitted = None;
        self.activity.rejected = None;
        self.queue.cancelled_followups.clear();
        self.activity.checks.clear();
        self.modal_ui.last_patch = None;
        self.modal_ui.review_drafts = Default::default();
        self.session.id = None;
        self.session_goal = None;
        self.activity.goal_elapsed = std::time::Duration::ZERO;
        self.session.name.clear();
        self.session.summary.clear();
    }

    pub(crate) fn current_session_title(&self) -> Option<String> {
        let summary = self.session.summary.trim();
        if !summary.is_empty() {
            Some(summary.to_string())
        } else {
            let name = self.session.name.trim();
            if !name.is_empty() {
                Some(name.to_string())
            } else {
                None
            }
        }
    }

    pub fn next_queued_input_id(&mut self) -> u64 {
        let id = self.queue.next_queued_input_id;
        self.queue.next_queued_input_id = self.queue.next_queued_input_id.saturating_add(1);
        id
    }

    pub fn first_queued_input(&self) -> Option<&QueuedInput> {
        self.queue.queued_inputs.first()
    }

    pub fn last_queued_input(&self) -> Option<&QueuedInput> {
        self.queue.queued_inputs.last()
    }

    pub(super) fn promote_queued_input_to_steer(&mut self, id: u64) {
        self.set_queued_delivery(id, FollowUpDelivery::Steer);
    }

    /// Change how a pending message is delivered, and what its row says.
    pub(crate) fn set_queued_delivery(&mut self, id: u64, to: FollowUpDelivery) {
        let Some(queued) = self
            .queue
            .queued_inputs
            .iter_mut()
            .find(|queued| queued.id == id)
        else {
            return;
        };
        queued.delivery = to;

        let transcript_index = self
            .transcript
            .iter()
            .position(|item| {
                matches!(item, TranscriptItem::QueuedUserMessage { id: item_id, .. } if *item_id == id)
            });
        if let Some(TranscriptItem::QueuedUserMessage { delivery, .. }) =
            transcript_index.and_then(|index| self.transcript.get_mut(index))
        {
            *delivery = to;
        }
    }

    pub fn queued_input_ids(&self) -> Vec<u64> {
        self.queue
            .queued_inputs
            .iter()
            .map(|queued| queued.id)
            .collect()
    }

    pub fn next_deferred_command_id(&mut self) -> u64 {
        let id = self.queue.next_deferred_command_id;
        self.queue.next_deferred_command_id = self.queue.next_deferred_command_id.saturating_add(1);
        id
    }

    pub(super) fn push_transcript_item(&mut self, item: TranscriptItem) {
        self.transcript.push_item(
            item,
            &mut self.selection.transcript_focus,
            &mut self.selection.transcript,
        );
    }

    /// Append a context-compaction status, collapsing onto the previous row when
    /// the most recent (non-queued) transcript item is already a compaction
    /// status, so back-to-back compactions don't pile up.
    pub(super) fn push_or_collapse_compaction_status(&mut self, text: String) {
        let tail = self.transcript.first_trailing_queued_index();
        if tail > 0
            && let Some(TranscriptItem::CommandOutput {
                kind: crate::tui::event::CommandOutputKind::CompactionStatus,
                text: existing,
            }) = self.transcript.get_mut(tail - 1)
        {
            *existing = text;
            return;
        }
        self.push_transcript_item(TranscriptItem::CommandOutput {
            kind: crate::tui::event::CommandOutputKind::CompactionStatus,
            text,
        });
    }

    /// A queued message has already been recorded in history. Its budget
    /// confirmation may arrive after the user began an unrelated draft.
    pub(crate) fn record_submission(
        &mut self,
        source: crate::tui::event::SubmissionSource,
        text: String,
    ) {
        self.plan_run.todo_finished_earlier = crate::todo::all_finished(&self.todo);
        self.activity.rejected = None;
        self.activity.rejected_recovery = None;
        self.activity.submitted_recovery = None;
        self.activity.submitted = match source {
            crate::tui::event::SubmissionSource::Composer
                if !self.input().trim_start().starts_with('/') =>
            {
                self.activity.submitted_recovery = self.composer.recovery.take();
                Some(self.composer.content())
            }
            _ => None,
        };
        match source {
            crate::tui::event::SubmissionSource::Composer => {
                self.reduce(crate::tui::event::AppAction::Input(
                    crate::tui::event::InputAction::SubmitInput(text),
                ))
            }
            crate::tui::event::SubmissionSource::Queue => {
                self.push_transcript_item(TranscriptItem::UserMessage { text })
            }
        }
    }

    /// Record a successful resubmission without rewriting the receipt of
    /// the original run or duplicating the message in model history.
    pub(super) fn acknowledge_recovery(&mut self) {
        let Some(id) = self.activity.submitted_recovery.take() else {
            return;
        };
        let index = self.transcript.iter().rposition(|item| {
            matches!(
                item, TranscriptItem::FollowUpMessage(message)
                    if message.run_id == id.run && message.request_id == id.request
                        && message.state == crate::protocol::FollowUpState::Interrupted
            )
        });
        if let Some(index) = index
            && let TranscriptItem::FollowUpMessage(message) = &mut self.transcript[index]
        {
            message.recovery = Some(crate::protocol::FollowUpRecovery::Resent);
            self.composer.forget_recovery(&id);
        }
    }

    pub(super) fn finish_input_submission(&mut self, text: String) {
        if self.composer.chips.is_empty() {
            self.composer.remember_prompt(self.session.id, text);
        } else {
            self.composer
                .push_history_content(self.session.id, self.composer.content());
        }
        self.composer.clear_content();
        self.composer.reset_navigation();
        self.reset_composer_scroll();
        self.completion = CompletionState::default();
    }

    pub(super) fn enqueue_follow_up(
        &mut self,
        id: u64,
        text: String,
        content: ComposerContent,
        mode: AgentMode,
        delivery: FollowUpDelivery,
    ) {
        let history = if content.chips.is_empty() {
            ComposerContent {
                text: text.replace(super::composer::CHIP_SENTINEL, ""),
                chips: Vec::new(),
            }
        } else {
            content.clone()
        };
        self.composer.remember_queued(self.session.id, id, history);
        self.composer.clear_content();
        self.composer.reset_navigation();
        self.reset_composer_scroll();
        self.completion = CompletionState::default();
        self.queue.queued_inputs.push(QueuedInput {
            id,
            text: text.clone(),
            content,
            mode,
            delivery,
        });
        self.push_transcript_item(TranscriptItem::QueuedUserMessage { id, text, delivery });
        self.maybe_scroll_to_bottom_current();
    }

    pub fn focused_queued_input_id(&self) -> Option<u64> {
        let index = self.selection.transcript_focus?;
        match self.transcript.get(index) {
            Some(TranscriptItem::QueuedUserMessage { id, .. }) => Some(*id),
            _ => None,
        }
    }

    /// Keep a stopped follow-up as transcript evidence, never as runnable input.
    /// Only the visible label survives restart for pasted content. The in-memory
    /// history still owns the original chip payload.
    pub(crate) fn interrupt_queued_input(&mut self) {
        self.interrupt_queued_prefix(self.queue.queued_inputs.len());
    }

    /// Keep later inputs runnable if they were added after a pending steer.
    pub(crate) fn interrupt_queued_prefix(&mut self, count: usize) {
        use crate::protocol::{FollowUpMessage, FollowUpState};
        let run_id = format!("tui-{}", uuid::Uuid::now_v7());
        let count = count.min(self.queue.queued_inputs.len());
        for queued in self.queue.queued_inputs.drain(..count) {
            let Some(index) = self.transcript.iter().position(|item| {
                matches!(
                    item, TranscriptItem::QueuedUserMessage { id, .. } if *id == queued.id
                )
            }) else {
                continue;
            };
            let request_id = format!("tui-{}", queued.id);
            self.composer.mark_interrupted(
                queued.id,
                super::composer::RecoveryId {
                    run: run_id.clone(),
                    request: request_id.clone(),
                },
            );
            self.queue
                .cancelled_followups
                .insert(queued.id, run_id.clone());
            self.transcript[index] = TranscriptItem::FollowUpMessage(FollowUpMessage {
                run_id: run_id.clone(),
                request_id,
                text: queued.text,
                recovery: Some(if queued.content.chips.is_empty() {
                    crate::protocol::FollowUpRecovery::Text
                } else {
                    crate::protocol::FollowUpRecovery::RequiresAttachments
                }),
                images: Vec::new(),
                state: FollowUpState::Interrupted,
            });
        }
        self.maybe_scroll_to_bottom_current();
    }

    pub(super) fn mark_queued_user_message_sent(&mut self, id: u64, text: String) {
        if let Some(run_id) = self.queue.cancelled_followups.remove(&id) {
            let request = format!("tui-{id}");
            if let Some(index) = self.transcript.iter().position(|item| matches!(
                item, TranscriptItem::FollowUpMessage(message) if message.run_id == run_id && message.request_id == request
            )) {
                self.transcript[index] = TranscriptItem::UserMessage { text };
                self.composer.forget_recovery(&super::composer::RecoveryId { run: run_id, request });
                self.set_session_toast("Message was delivered before cancellation.");
                return;
            }
        }
        self.queue.queued_inputs.retain(|queued| queued.id != id);
        if let Some(index) = self
            .queue
            .removed_queued_input_ids
            .iter()
            .position(|removed| *removed == id)
        {
            self.queue.removed_queued_input_ids.remove(index);
            self.set_session_toast(
                "Message was already sent; cancellation arrived too late.".to_string(),
            );
        }

        // Index-precise (`position` + `get_mut`) so the layout cache
        // invalidates only the promoted item, not the whole transcript.
        let index = self.transcript.iter().position(|item| {
            matches!(item, TranscriptItem::QueuedUserMessage { id: item_id, .. } if *item_id == id)
        });
        if let Some(item) = index.and_then(|index| self.transcript.get_mut(index)) {
            *item = TranscriptItem::UserMessage { text };
        } else {
            self.push_transcript_item(TranscriptItem::UserMessage { text });
        }
    }

    pub(super) fn remove_queued_input(&mut self, id: u64) {
        let queue_len = self.queue.queued_inputs.len();
        self.queue.queued_inputs.retain(|queued| queued.id != id);
        let queue_changed = self.queue.queued_inputs.len() != queue_len;
        if queue_changed {
            const MAX_REMOVED_IDS: usize = 128;
            if self.queue.removed_queued_input_ids.len() == MAX_REMOVED_IDS {
                self.queue.removed_queued_input_ids.pop_front();
            }
            self.queue.removed_queued_input_ids.push_back(id);
        }

        let Some(index) = self.transcript.iter().position(|item| {
            matches!(item, TranscriptItem::QueuedUserMessage { id: item_id, .. } if *item_id == id)
        }) else {
            if queue_changed {
                self.maybe_scroll_to_bottom_current();
            }
            return;
        };

        self.transcript.remove(index);
        if let Some(focus) = self.selection.transcript_focus {
            self.selection.transcript_focus = if self.transcript.is_empty() {
                None
            } else if focus == index {
                Some(index.min(self.transcript.len().saturating_sub(1)))
            } else if focus > index {
                Some(focus - 1)
            } else {
                Some(focus)
            };
        }
        self.selection.transcript = None;
        self.maybe_scroll_to_bottom_current();
    }
}

#[cfg(test)]
mod tests {
    use crate::tui::event::{CoreAction, InputAction};

    use super::*;
    use crate::tui::event::{AppAction, Focus, UiEvent};

    fn app() -> AppState {
        AppState::new(
            "codex",
            "test-model".to_string(),
            "workspace".to_string(),
            None,
        )
    }

    #[test]
    fn queue_input_clears_composer_and_adds_pending_block() {
        let mut app = app();
        app.composer.set_text("queued text".to_string());
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 42,
                text: "queued text".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));

        assert_eq!(app.input(), "");
        assert_eq!(app.composer.text, "");
        assert_eq!(
            app.queue.queued_inputs,
            vec![QueuedInput {
                id: 42,
                text: "queued text".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
                delivery: FollowUpDelivery::Steer,
            }]
        );
        assert_eq!(
            app.composer.history_contents(),
            vec![crate::tui::app::ComposerContent {
                text: "queued text".to_string(),
                chips: Vec::new()
            }]
        );
        assert!(matches!(
            app.transcript.last(),
            Some(TranscriptItem::QueuedUserMessage { id: 42, text, .. }) if text == "queued text"
        ));
    }

    #[test]
    fn interrupted_queue_recalls_distinct_pastes_with_identical_labels() {
        let mut app = app();
        let mut submissions = Vec::new();
        for (id, payload) in [(1, "one\ntwo"), (2, "three\nfour")] {
            assert!(app.composer.insert_text_chip(payload));
            app.composer
                .insert_image_chip(crate::tui::image_paste::EncodedImage {
                    base64: "AQ==".to_string(),
                    byte_len: 1,
                    width: 1,
                    height: 1,
                });
            let submission = app.composer.submission();
            app.enqueue_follow_up(
                id,
                submission.display_text.clone(),
                app.composer.content(),
                AgentMode::Coding,
                FollowUpDelivery::Steer,
            );
            submissions.push(submission);
        }
        assert_eq!(submissions[0].display_text, submissions[1].display_text);
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::DropQueuedInput,
        )));
        app.composer.set_text("still typing".into());
        for expected in submissions.iter().rev() {
            app.composer.history_prev();
            assert_eq!(&app.composer.submission(), expected);
        }
        app.composer.history_next();
        app.composer.history_next();
        assert_eq!(app.input(), "still typing");
    }

    #[test]
    fn queued_delivery_converts_pending_block_to_user_message() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "queued text".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));

        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::QueuedUserMessageSent {
                id: 1,
                text: "queued text".to_string(),
            },
        )));

        assert!(app.queue.queued_inputs.is_empty());
        assert!(matches!(
            app.transcript.as_slice(),
            [TranscriptItem::UserMessage { text }] if text == "queued text"
        ));
    }

    #[test]
    fn queued_inputs_append_fifo_and_clear_composer() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
        app.composer.set_text("second".to_string());
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 2,
                text: "second".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Planning,
            },
        )));

        assert_eq!(app.input(), "");
        assert_eq!(app.composer.text, "");
        assert_eq!(
            app.queue.queued_inputs,
            vec![
                QueuedInput {
                    id: 1,
                    text: "first".to_string(),
                    content: crate::tui::app::ComposerContent::default(),
                    mode: AgentMode::Coding,
                    delivery: FollowUpDelivery::Steer,
                },
                QueuedInput {
                    id: 2,
                    text: "second".to_string(),
                    content: crate::tui::app::ComposerContent::default(),
                    mode: AgentMode::Planning,
                    delivery: FollowUpDelivery::Steer,
                }
            ]
        );
        assert_eq!(
            app.transcript
                .iter()
                .filter(|item| matches!(item, TranscriptItem::QueuedUserMessage { .. }))
                .count(),
            2
        );
    }

    #[test]
    fn queued_inputs_stay_at_bottom_when_output_arrives() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "queued".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));

        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Status(
            "working".to_string(),
        ))));

        assert!(matches!(
            app.transcript.as_slice(),
            [
                TranscriptItem::CommandOutput { text, .. },
                TranscriptItem::QueuedUserMessage {
                    id: 1,
                    text: queued,
                    ..
                }
            ] if text == "working" && queued == "queued"
        ));
    }

    #[test]
    fn consecutive_compaction_statuses_collapse_to_one_row() {
        let mut app = app();
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::CompactionStatus("first".to_string()),
        )));
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::CompactionStatus("second".to_string()),
        )));

        assert!(matches!(
            app.transcript.as_slice(),
            [TranscriptItem::CommandOutput {
                kind: crate::tui::event::CommandOutputKind::CompactionStatus,
                text,
            }] if text == "second"
        ));
    }

    #[test]
    fn compaction_status_after_other_output_does_not_collapse() {
        let mut app = app();
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::CompactionStatus("first".to_string()),
        )));
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Status(
            "other".to_string(),
        ))));
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::CompactionStatus("second".to_string()),
        )));

        assert_eq!(app.transcript.as_slice().len(), 3);
    }

    #[test]
    fn cancel_queued_input_removes_only_matching_pending_block() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 2,
                text: "second".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Planning,
            },
        )));
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(0);

        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelQueuedInput { id: 1 },
        )));

        assert_eq!(
            app.queue.queued_inputs,
            vec![QueuedInput {
                id: 2,
                text: "second".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Planning,
                delivery: FollowUpDelivery::Steer,
            }]
        );
        assert!(matches!(
            app.transcript.as_slice(),
            [TranscriptItem::QueuedUserMessage { id: 2, text, .. }] if text == "second"
        ));
        assert_eq!(app.selection.transcript_focus, Some(0));
    }

    #[test]
    fn cancel_focused_queued_input_deletes_focused_queue_item() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 2,
                text: "second".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
        app.focus = Focus::Transcript;
        app.selection.transcript_focus = Some(1);

        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::CancelFocusedQueuedInput,
        )));

        assert_eq!(
            app.queue.queued_inputs,
            vec![QueuedInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
                delivery: FollowUpDelivery::Steer,
            }]
        );
        assert!(matches!(
            app.transcript.as_slice(),
            [TranscriptItem::QueuedUserMessage { id: 1, text, .. }] if text == "first"
        ));
    }

    #[test]
    fn late_sent_acknowledgement_reports_that_withdrawal_lost_the_race() {
        let mut app = app();
        app.focus = Focus::Input;
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 42,
                text: "follow up".into(),
                content: ComposerContent {
                    text: "follow up".into(),
                    chips: Vec::new(),
                },
                mode: AgentMode::Coding,
            },
        )));
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::WithdrawQueuedInput,
        )));
        app.reduce(AppAction::Core(CoreAction::Agent(
            UiEvent::QueuedUserMessageSent {
                id: 42,
                text: "follow up".into(),
            },
        )));
        assert_eq!(app.input(), "follow up");
        assert!(
            matches!(app.transcript.as_slice(), [TranscriptItem::UserMessage { text }] if text == "follow up")
        );
        assert!(
            app.notices
                .session_toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("already sent"))
        );
    }

    #[test]
    fn withdraw_queued_input_restores_most_recent_message_to_composer() {
        let mut app = app();
        app.focus = Focus::Input;
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 2,
                text: "second".to_string(),
                content: crate::tui::app::ComposerContent {
                    text: "second".to_string(),
                    chips: Vec::new(),
                },
                mode: AgentMode::Planning,
            },
        )));

        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::WithdrawQueuedInput,
        )));

        assert_eq!(app.input(), "second");
        assert_eq!(app.composer.text, "second");
        assert_eq!(
            app.queue.queued_inputs,
            vec![QueuedInput {
                id: 1,
                text: "first".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
                delivery: FollowUpDelivery::Steer,
            }]
        );
        assert!(matches!(
            app.transcript.as_slice(),
            [TranscriptItem::QueuedUserMessage { id: 1, text, .. }] if text == "first"
        ));
    }

    #[test]
    fn stopped_paste_recovery_preserves_payload_draft_and_eviction() {
        let mut app = app();
        for (id, value) in [(1, "one\ntwo"), (2, "three\nfour")] {
            assert!(app.composer.insert_text_chip(value));
            app.enqueue_follow_up(
                id,
                app.composer.submission().display_text,
                app.composer.content(),
                AgentMode::Coding,
                FollowUpDelivery::Queue,
            );
        }
        let expected = app.composer.history_contents().last().unwrap().clone();
        app.interrupt_queued_input();
        app.composer.set_text("unrelated draft".into());
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.input(), "unrelated draft");
        app.composer.clear_content();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.composer.content(), expected);
        app.composer.clear_content();
        for i in 0..2000 {
            app.composer.push_history(format!("different {i}"));
        }
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
    }

    #[test]
    fn a_message_that_a_hook_stopped_can_be_edited_and_an_unfinished_one_cannot() {
        use crate::agent::{CompletionFailureOutcome, CompletionGap, CompletionGuardFailure};
        use crate::tui::event::{AgentRunOutcome, RunEvent, RuntimeEvent};
        for (gap, editable) in [
            (CompletionGap::PromptBlocked, true),
            (CompletionGap::StopBlocked, false),
        ] {
            let mut app = app();
            app.composer.set_text("Look up customer 7".into());
            app.activity.submitted = Some(app.composer.content());
            app.composer.clear_content();
            app.apply_runtime_event(RuntimeEvent::Run(RunEvent::Finished(Ok(
                AgentRunOutcome::Incomplete(CompletionGuardFailure {
                    outcome: CompletionFailureOutcome::Blocked,
                    gaps: vec![gap],
                    detail: String::new(),
                }),
            ))));
            assert_eq!(app.activity.rejected.is_some(), editable);
        }
    }

    #[test]
    fn rejected_prompt_recovery_never_replaces_a_new_draft() {
        let mut app = app();
        assert!(app.composer.insert_text_chip("first\nsecond"));
        let rejected = app.composer.content();
        app.activity.rejected = Some(rejected.clone());
        app.composer.set_text("new draft".into());
        app.reduce(AppAction::Input(InputAction::EditRejected));
        assert_eq!(app.input(), "new draft");
        app.composer.clear_content();
        app.reduce(AppAction::Input(InputAction::EditRejected));
        assert_eq!(app.composer.content(), rejected);
        assert!(app.activity.rejected.is_none());
    }

    #[test]
    fn history_and_f3_share_exact_receipts_even_for_identical_drafts() {
        use crate::tui::event::SubmissionSource;
        let mut app = app();
        for id in [21, 22] {
            app.composer.set_text("same".into());
            app.enqueue_follow_up(
                id,
                "same".into(),
                app.composer.content(),
                AgentMode::Coding,
                FollowUpDelivery::Queue,
            );
        }
        app.interrupt_queued_input();
        app.composer.set_text("same".into());
        app.record_submission(SubmissionSource::Composer, "same".into());
        app.acknowledge_recovery();
        app.composer.history_prev(); // newly typed, unbound
        assert!(app.composer.recovery.is_none());
        app.composer.history_prev();
        assert_eq!(app.composer.recovery.as_ref().unwrap().request, "tui-22");
        app.record_submission(SubmissionSource::Composer, "same".into());
        app.acknowledge_recovery();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.composer.recovery.as_ref().unwrap().request, "tui-21");
        app.record_submission(SubmissionSource::Composer, "same".into());
        app.acknowledge_recovery();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
    }

    #[test]
    fn missing_attachment_does_not_block_earlier_text() {
        let mut app = app();
        app.composer.set_text("earlier".into());
        app.enqueue_follow_up(
            1,
            "earlier".into(),
            app.composer.content(),
            AgentMode::Coding,
            FollowUpDelivery::Queue,
        );
        assert!(app.composer.insert_text_chip("private\ncontent"));
        app.enqueue_follow_up(
            2,
            app.composer.submission().display_text,
            app.composer.content(),
            AgentMode::Coding,
            FollowUpDelivery::Queue,
        );
        app.interrupt_queued_input();
        app.composer = Default::default();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.input(), "earlier");
        assert!(
            app.notices
                .session_toast
                .as_ref()
                .unwrap()
                .text
                .contains("Skipped 1")
        );
        app.record_submission(
            crate::tui::event::SubmissionSource::Composer,
            "earlier".into(),
        );
        app.acknowledge_recovery();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
        assert!(
            app.notices
                .session_toast
                .as_ref()
                .unwrap()
                .text
                .contains("Attachments unavailable")
        );
    }

    #[test]
    fn normal_history_keeps_pasted_chips_atomic() {
        let mut app = app();
        assert!(app.composer.insert_text_chip("a\nb\nc\nd"));
        let original = app.composer.content();
        app.record_submission(
            crate::tui::event::SubmissionSource::Composer,
            app.composer.submission().transcript_text,
        );
        app.composer.history_prev();
        assert_eq!(app.composer.content(), original);
    }

    #[test]
    fn recovery_advances_only_after_resubmission_is_acknowledged() {
        use crate::tui::event::{AgentRunOutcome, RunEvent, RuntimeEvent, SubmissionSource};
        let mut app = app();
        for (id, text) in [(1, "first"), (2, "explain [Text 1: 4 lines] and [Image 1]")] {
            app.composer.set_text(text.into());
            app.enqueue_follow_up(
                id,
                text.into(),
                app.composer.content(),
                AgentMode::Coding,
                FollowUpDelivery::Queue,
            );
        }
        app.interrupt_queued_input();
        for _ in 0..2 {
            app.reduce(AppAction::Input(InputAction::RestoreUnsent));
            assert_eq!(app.input(), "explain [Text 1: 4 lines] and [Image 1]");
            app.composer.clear_content();
        }
        for text in ["explain [Text 1: 4 lines] and [Image 1]", "first"] {
            app.reduce(AppAction::Input(InputAction::RestoreUnsent));
            assert_eq!(app.input(), text);
            app.composer.insert_char('!');
            app.record_submission(SubmissionSource::Composer, format!("{text}!"));
            app.apply_runtime_event(RuntimeEvent::Run(RunEvent::Finished(Ok(
                AgentRunOutcome::Completed,
            ))));
        }
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
        assert_eq!(app.transcript.iter().filter(|item| matches!(item,
            TranscriptItem::FollowUpMessage(message) if message.recovery == Some(crate::protocol::FollowUpRecovery::Resent)
                && message.state == crate::protocol::FollowUpState::Interrupted
        )).count(),2);
    }

    #[test]
    fn real_paste_recovery_tracks_each_draft_and_fails_closed_after_history_loss() {
        let mut app = app();
        for (id, text) in [(1, "a\nb"), (2, "c\nd")] {
            assert!(app.composer.insert_text_chip(text));
            app.enqueue_follow_up(
                id,
                app.composer.submission().display_text,
                app.composer.content(),
                AgentMode::Coding,
                FollowUpDelivery::Queue,
            );
        }
        app.interrupt_queued_input();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.composer.submission().transcript_text, "c\nd");
        app.record_submission(crate::tui::event::SubmissionSource::Composer, "c\nd".into());
        app.acknowledge_recovery();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.composer.submission().transcript_text, "a\nb");
        app.composer = Default::default();
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
    }

    #[test]
    fn stopped_followup_is_editable_but_a_late_ack_revokes_recovery() {
        let mut app = app();
        app.enqueue_follow_up(
            11,
            "draft".into(),
            ComposerContent::default(),
            AgentMode::Coding,
            FollowUpDelivery::Queue,
        );
        app.interrupt_queued_input();
        assert!(app.queue.queued_inputs.is_empty());
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert_eq!(app.input(), "draft");
        app.composer.clear_content();
        app.mark_queued_user_message_sent(11, "draft".to_string());
        app.reduce(AppAction::Input(InputAction::RestoreUnsent));
        assert!(app.input().is_empty());
        assert_eq!(app.transcript.len(), 1);
    }

    #[test]
    fn drop_queued_input_removes_pending_block() {
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::SteerInput {
                id: 1,
                text: "queued text".to_string(),
                content: crate::tui::app::ComposerContent::default(),
                mode: AgentMode::Coding,
            },
        )));

        app.reduce(AppAction::Input(InputAction::Queue(
            crate::tui::event::QueueAction::DropQueuedInput,
        )));

        assert!(app.queue.queued_inputs.is_empty());
        assert!(app.transcript.is_empty());
    }
}
