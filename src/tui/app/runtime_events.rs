//! Apply runtime notifications after the event loop handles external effects.
use super::*;
use crate::agent::WaitReason;
use crate::tui::event::UiError;
use crate::tui::event::{CommandEvent, ModalEvent, RunEvent, UpdateEvent, WorkspaceEvent};

type RunResult = Result<AgentRunOutcome, UiError>;

impl AppState {
    pub(super) fn apply_runtime_event(&mut self, event: RuntimeEvent) {
        match event {
            RuntimeEvent::Run(event) => self.apply_run_event(event),
            RuntimeEvent::Command(event) => self.apply_command_event(event),
            RuntimeEvent::Modal(event) => self.apply_modal_event(event),
            // Peer messages and repository maps are handled by the event loop.
            RuntimeEvent::Peer(_) | RuntimeEvent::Workspace(WorkspaceEvent::RepoMapReady(_)) => {}
            RuntimeEvent::Workspace(WorkspaceEvent::BranchChanged(branch)) => {
                self.workspace.branch = branch
            }
            RuntimeEvent::Update(UpdateEvent::Notice(notice)) => self.notices.update = Some(notice),
            RuntimeEvent::Update(UpdateEvent::CommandFinished {
                message,
                kind,
                staged_notice,
            }) => self.apply_update_result(message, kind, staged_notice),
            RuntimeEvent::TaskPanicked(text) => self.apply_task_panic(text),
        }
    }

    fn apply_run_event(&mut self, event: RunEvent) {
        match event {
            RunEvent::Started => self.start_agent_activity(),
            // Completion reports remain available to headless and persistence
            // consumers, but are not interactive transcript cards.
            RunEvent::CompletionReport(report) => drop(report),
            RunEvent::Finished(result) => self.apply_agent_finish(result),
            RunEvent::PersonaModelApplied(selection) => {
                let selection = *selection;
                self.provider = selection.provider;
                self.model = selection.model;
                self.reasoning = selection.reasoning;
            }
        }
    }

    fn apply_command_event(&mut self, event: CommandEvent) {
        match event {
            CommandEvent::McpPromptDraft { generation, text } => {
                if generation == self.command_generation
                    && matches!(self.task_state, TaskState::Idle)
                    && self.input().is_empty()
                {
                    self.composer.replace_text_keep_chips(text);
                }
            }
            CommandEvent::Finished(event)
            | CommandEvent::CatalogReloaded { outcome: event, .. } => {
                self.apply_command_outcome(*event)
            }
            CommandEvent::BackgroundTaskRemovalFinished { task_id, error } => {
                self.apply_task_removal(task_id, error)
            }
        }
    }

    fn apply_modal_event(&mut self, event: ModalEvent) {
        match event {
            ModalEvent::WizardFetchFinished { request_id, result } => {
                self.apply_wizard_fetch(request_id, result)
            }
            ModalEvent::ComposerDescriptionExtended { request_id, result } => {
                self.apply_composer_extension(request_id, result)
            }
            ModalEvent::RefreshSourceCompleted {
                generation,
                index,
                source,
            } => {
                self.reduce(AppAction::Modal(ModalAction::RefreshSourceUpdate {
                    generation,
                    index,
                    source,
                }));
            }
            ModalEvent::RefreshAllSourcesCompleted { generation } => {
                self.reduce(AppAction::Modal(ModalAction::RefreshFinished {
                    generation,
                }));
            }
        }
    }

    fn apply_agent_finish(&mut self, result: RunResult) {
        let finished_at = Instant::now();
        let finished_mode = self
            .persona
            .running_persona
            .as_ref()
            .and_then(crate::agent::ActivePersona::builtin)
            .unwrap_or_else(|| self.active_mode());
        self.plan_run.pending_safe_plan_start_confirmation =
            matches!(&result, Ok(AgentRunOutcome::Completed))
                && finished_mode == crate::agent::AgentMode::Planning;
        let waiting_phase = self.update_wait_targets(&result);
        let waiting = waiting_phase.is_some();
        if !waiting {
            // The turn is over: reconcile any tool whose completion
            // event never landed so its spinner and group timer stop.
            // Skipped while waiting — subagents/peers are legitimately
            // still Running and must keep their spinners.
            self.reconcile_orphaned_running_tools(finished_at);
        }
        let advance = self.settle_run_status(&result, waiting);
        self.task_state = TaskState::Idle;
        self.finish_activity(finished_at, waiting_phase);
        self.show_run_outcome(result);
        if self.plan_run.plan_execution.is_some() && !waiting {
            self.plan_run.phase_advance = Some(advance);
        }
    }
    fn update_wait_targets(&mut self, result: &RunResult) -> Option<String> {
        self.queue.waiting_for_peer = None;
        self.queue.waiting_for_background_work = None;
        let Ok(AgentRunOutcome::Waiting(reason)) = result else {
            return None;
        };
        match reason {
            WaitReason::Peer(wait) => {
                self.queue.waiting_for_peer = Some(*wait);
                Some(format!("Waiting for peer #{}", wait.session_id))
            }
            WaitReason::BackgroundWork(wait) => {
                self.queue.waiting_for_background_work = Some(wait.clone());
                Some(format!("Waiting for {}", wait.target_id))
            }
            WaitReason::Subagents(_) => Some("Waiting for subagents".into()),
            WaitReason::StartNewPlan => None,
        }
    }

    fn settle_run_status(&mut self, result: &RunResult, waiting: bool) -> PhaseAdvance {
        // The event itself says whether the run was interrupted — the
        // old task_state heuristic raced with `UiEvent::Interrupted`
        // (which resets Cancelling → Idle before this event lands),
        // making a Ctrl+C'd phase read as a success and auto-advance.
        // Keep the state check as a backstop for cancels the run
        // couldn't observe before finishing.
        let completion_cancelled = matches!(
            result,
            Ok(AgentRunOutcome::Incomplete(failure))
                if failure.outcome == crate::agent::CompletionFailureOutcome::Cancelled
        );
        let interrupted = matches!(
            result,
            Ok(AgentRunOutcome::Interrupted | AgentRunOutcome::BudgetExhausted(_))
        ) || completion_cancelled
            || matches!(self.task_state, TaskState::Cancelling);
        let run_failed = result.is_err()
            || matches!(result, Ok(AgentRunOutcome::Failed))
            || matches!(
                result,
                Ok(AgentRunOutcome::Incomplete(failure))
                    if failure.outcome != crate::agent::CompletionFailureOutcome::Cancelled
            );
        let unverified = matches!(
            result,
            Ok(AgentRunOutcome::Incomplete(failure))
                if failure.outcome == crate::agent::CompletionFailureOutcome::Unverified
        );
        // BudgetExhausted is treated as success for phase advancement —
        // the agent completed its work but hit the turn/time limit.
        // Only a real interrupt (Ctrl+C) or actual failure halts phases.
        let phase_interrupted = matches!(self.task_state, TaskState::Cancelling)
            || matches!(result, Ok(AgentRunOutcome::Interrupted))
            || completion_cancelled;
        // A fresh-plan transition is ignored after interruption.
        self.plan_run.pending_start_new_plan = matches!(
            result,
            Ok(AgentRunOutcome::Waiting(
                crate::agent::WaitReason::StartNewPlan
            ))
        ) && !interrupted;
        self.session.terminal_reason = match result {
            Ok(AgentRunOutcome::BudgetExhausted(reason)) => Some(*reason),
            _ => None,
        };
        self.session.status = if waiting {
            SessionStatus::Active
        } else if interrupted {
            SessionStatus::Interrupted
        } else if unverified {
            SessionStatus::Unverified
        } else if run_failed {
            SessionStatus::Failed
        } else {
            SessionStatus::Completed
        };

        if run_failed || phase_interrupted {
            PhaseAdvance::Halt
        } else {
            PhaseAdvance::Continue
        }
    }

    fn finish_activity(&mut self, finished_at: Instant, waiting_phase: Option<String>) {
        let keep_background_group = self
            .stream
            .active_execution_group_id
            .is_some_and(|group_id| {
                self.execution_group(group_id)
                    .is_some_and(|group| group.tools.iter().any(is_running_background_bash))
            });
        if let Some(group_id) = self.stream.active_execution_group_id
            && !keep_background_group
            && let Some(group) = self.execution_group_mut(group_id)
        {
            group.finished_at = Some(finished_at);
            self.stream.active_execution_group_id = None;
        }
        if keep_background_group {
            self.recompute_active_tools();
            self.activity.phase = Some(self.active_phase_text());
        } else {
            self.activity.active_tools.clear();
            self.activity.phase = waiting_phase;
        }
    }
    fn show_run_outcome(&mut self, result: RunResult) {
        match result {
            Err(err) => {
                self.push_transcript_item(TranscriptItem::Error { error: err });
                self.maybe_scroll_to_bottom_current();
            }
            // Every non-success run end narrates itself through the one
            // sentence `status_line` owns; `Completed` and `Waiting`
            // stay silent. Guard details remain in storage/headless.
            Ok(outcome) => {
                let incomplete = matches!(outcome, AgentRunOutcome::Incomplete(_))
                    .then(|| outcome.status_line())
                    .flatten();
                let repeated =
                    incomplete.is_some() && incomplete == self.activity.last_incomplete_line;
                self.activity.last_incomplete_line = incomplete;
                if repeated {
                    return;
                }
                if let Some(text) = outcome.status_line() {
                    self.push_transcript_item(TranscriptItem::CommandOutput {
                        kind: CommandOutputKind::Status,
                        text,
                    });
                    self.maybe_scroll_to_bottom_current();
                }
            }
        }
    }

    fn apply_command_outcome(&mut self, event: CommandOutcomeEvent) {
        match event {
            CommandOutcomeEvent::Applied {
                generation,
                clear_transcript,
                messages,
                provider,
                context_report,
                quit,
                open_modal,
            } => {
                // A generation-tagged command that was cancelled (which bumped
                // the generation) must not apply its stale result after the
                // UI returned to idle — drop it.
                if generation.is_some_and(|generation| generation != self.command_generation) {
                    return;
                }
                self.task_state = if quit {
                    TaskState::Exiting
                } else {
                    TaskState::Idle
                };
                if clear_transcript {
                    self.transcript.clear();
                    self.selection.transcript_focus = None;
                    self.selection.transcript = None;
                    self.selection.group_tool = None;
                    self.stream.expanded_execution_groups.clear();
                    self.stream.active_execution_group_id = None;
                    self.activity.active_tools.clear();
                    self.reset_next_execution_group_id();
                    self.scroll.scroll_transcript_focus_into_view = false;
                }
                for message in messages {
                    self.push_transcript_item(TranscriptItem::CommandOutput {
                        kind: message.kind,
                        text: message.text,
                    });
                }
                if let Some(selection) = provider {
                    let selection = *selection;
                    self.provider = selection.provider;
                    self.model = selection.model;
                    self.reasoning = selection.reasoning;
                }
                if let Some(report) = context_report {
                    self.latest_context_report = Some(*report);
                }
                if let Some(modal) = open_modal {
                    self.reduce(AppAction::Modal(ModalAction::OpenModal(modal)));
                }
                self.maybe_scroll_to_bottom_current();
            }
        }
    }

    fn start_agent_activity(&mut self) {
        self.plan_run.pending_safe_plan_start_confirmation = false;
        self.session.status = SessionStatus::Active;
        self.session.terminal_reason = None;
        self.queue.waiting_for_peer = None;
        self.queue.waiting_for_background_work = None;
    }

    fn apply_wizard_fetch(
        &mut self,
        request_id: u64,
        result: Result<crate::tui::local_model_wizard::WizardFetchOutcome, UiError>,
    ) {
        if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state })) =
            &mut self.modal
        {
            if state.active_fetch_request_id != Some(request_id) {
                return;
            }
            match result {
                Ok(outcome) => state.apply_fetch_success(outcome),
                Err(err) => state.apply_fetch_error(err.detail),
            }
        }
    }

    fn apply_composer_extension(&mut self, request_id: u64, result: Result<String, UiError>) {
        if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            &mut self.modal
        {
            if state.active_request_id != Some(request_id) {
                return;
            }
            match result {
                Ok(prompt) => state.apply_description_extension(prompt),
                Err(err) => state.apply_description_extension_error(err.detail),
            }
        }
    }

    fn apply_update_result(
        &mut self,
        message: String,
        kind: CommandOutputKind,
        staged_notice: Option<String>,
    ) {
        if let Some(notice) = staged_notice {
            self.notices.update = Some(notice);
        }
        if matches!(kind, CommandOutputKind::Error) {
            self.push_transcript_item(TranscriptItem::CommandOutput {
                kind,
                text: message,
            });
            self.maybe_scroll_to_bottom_current();
        } else {
            self.set_session_toast(message);
        }
    }

    fn apply_task_panic(&mut self, text: UiError) {
        self.mark_run_finished(Instant::now());
        self.task_state = TaskState::Idle;
        // A panic skips the normal AgentFinished path, so halt any phased
        // execution here too — otherwise a stale `plan_execution` could
        // arm phase_advance on a later unrelated run and hijack it into a
        // phase advance.
        self.clear_plan_execution();
        self.plan_run.phase_advance = None;
        self.push_transcript_item(TranscriptItem::Error { error: text });
        self.maybe_scroll_to_bottom_current();
    }

    fn apply_task_removal(&mut self, task_id: String, error: Option<UiError>) {
        let status = if let Some(error) = error {
            format!("Failed to remove {task_id}: {}", error.detail)
        } else {
            format!("Removed {task_id}.")
        };
        self.notices.task_list_status = Some(status);
    }
}
