//! One spawned agent run, from persona-model selection to the final
//! `AgentFinished` event.
//!
//! The body used to live inline in `TaskController::spawn_agent_task`, where
//! each of its seven failure exits sent its own `AgentFinished(Err(..))` and
//! then returned. Here every step returns `Result<_, UiError>` and
//! [`AgentRunJob::run_to_end`] reports the outcome exactly once.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::agent::{AgentRunResult, QueuedUserMessageCommand, RunCancellation};
use crate::goal::GoalRunLease;
use crate::run_budget::{RunBudgetExhaustion, refresh_session_time_exhaustion};
use crate::storage::{TaskOutcome, TaskRunId, TaskTerminalReason, TaskTerminalReasonCode};
use crate::tui::event::{AgentRunOutcome, RuntimeEvent, UiError};

use super::{
    CompletionRunContext, PersonaModelDeps, SessionRuntimeBudget, TaskRunIntent,
    apply_completion_report_status, apply_persona_model, attach_task_episode, begin_session_timing,
    begin_task_run, block_goal_after_failure, build_completion_report, capture_completion_baseline,
    finish_session_timing, finish_task_after_persistence_failure, finish_task_for_outcome,
    finish_task_run, persist_task_timing, session_timing_policy,
};

/// Everything one agent run needs, moved into its spawned task.
pub(super) struct AgentRunJob<F> {
    pub(super) sender: mpsc::UnboundedSender<RuntimeEvent>,
    pub(super) max_run_duration: Option<Duration>,
    pub(super) budget: Option<SessionRuntimeBudget>,
    pub(super) persona_model_deps: Option<PersonaModelDeps>,
    pub(super) persona: crate::agent::ActivePersona,
    pub(super) intent: TaskRunIntent,
    pub(super) completion: Option<CompletionRunContext>,
    /// Published as soon as the task row exists, so the controller can report
    /// the live run's id while it is still running.
    pub(super) task_run_id: Arc<tokio::sync::Mutex<Option<TaskRunId>>>,
    pub(super) cancellation: RunCancellation,
    pub(super) queue: mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    pub(super) run: F,
}

fn persistence_failed(err: &anyhow::Error) -> UiError {
    UiError::new("Persistence failed", format!("{err:#}"))
}

impl<F, Fut> AgentRunJob<F>
where
    F: FnOnce(RunCancellation, mpsc::UnboundedReceiver<QueuedUserMessageCommand>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<AgentRunResult>>,
{
    /// Run the job and send its single `AgentFinished` event.
    pub(super) async fn run_to_end(self) {
        let sender = self.sender.clone();
        let finished = self.execute().await;
        let _ = sender.send(RuntimeEvent::AgentFinished(finished));
    }

    async fn execute(self) -> Result<AgentRunOutcome, UiError> {
        let Self {
            sender,
            max_run_duration,
            budget,
            persona_model_deps,
            persona,
            intent,
            completion,
            task_run_id: shared_task_run_id,
            cancellation,
            queue,
            run,
        } = self;
        let budget = budget.as_ref();
        let completion = completion.as_ref();

        // Every run starts under the model its persona selected: the
        // per-mode `/model` entry (Coding/Planning) or a custom agent's
        // `model:`. Applied here — the single choke point for all agent
        // dispatch paths (submit, queued, retry, implement, phases,
        // continuations) — before the run future takes the agent lock.
        if let Some(deps) = &persona_model_deps
            && let Some(selection) = apply_persona_model(deps, &persona).await
        {
            let _ = sender.send(RuntimeEvent::PersonaModelApplied(Box::new(selection)));
        }
        let session_timing = begin_session_timing(budget)
            .await
            .map_err(|err| persistence_failed(&err))?;
        let session_id = session_timing.map(|timing| timing.session_id);
        let explicit_goal = match completion {
            Some(context) => context.agent.lock().await.goal.active_run_lease().await,
            None => None,
        };
        let intent = explicit_goal
            .as_ref()
            .map_or(intent, |goal| TaskRunIntent::ExplicitGoal {
                id: goal.record.id.clone(),
                objective: goal.record.objective.clone(),
            });
        let task_run_id = match begin_task_run(budget, session_id, intent).await {
            Ok(task_run_id) => task_run_id,
            Err(err) => {
                let _ = finish_session_timing(budget, session_id).await;
                block_goal_after_failure(
                    completion,
                    explicit_goal.as_ref(),
                    "Could not start the task.",
                )
                .await;
                return Err(persistence_failed(&err));
            }
        };
        *shared_task_run_id.lock().await = task_run_id;
        // Re-anchor the run clock before the run future takes the agent lock:
        // one agent serves every task run of the session, so a run must not
        // inherit the previous run's intervals — and because a checkpoint is
        // the only thing that consumes them, a session that never re-anchored
        // would keep them for the whole process lifetime.
        // The session budget rides on the same restored state as the other
        // session counters: a resumed session must enforce the remainder, not
        // the full limit, and a later run in this process must not restart a
        // cumulative reading at zero.
        if let Some(context) = completion {
            let mut agent = context.agent.lock().await;
            if let Some(timing) = session_timing {
                agent.restore_session_time(timing.active_compute_ms, timing.active_run_ms);
            }
            agent.begin_timing_run();
            agent.defer_goal_finalization = explicit_goal.is_some();
        }
        let completion_baseline = match completion {
            Some(context) => {
                context.sink.begin_completion_run();
                Some(capture_completion_baseline(context, budget, session_id).await)
            }
            None => None,
        };
        let selected_timeout = crate::run_budget::select_budget_timeout(
            max_run_duration,
            budget.and_then(|runtime| runtime.max_active_duration),
            session_timing.map_or(0, |timing| timing.active_run_ms),
            budget.map_or_else(session_timing_policy, |runtime| runtime.timing_policy),
        );
        let preflight_exhaustion = selected_timeout
            .filter(|(duration, _)| duration.is_zero())
            .map(|(_, exhaustion)| exhaustion);
        let run_time_exhausted = Arc::new(AtomicBool::new(false));
        let timeout_task = selected_timeout
            .filter(|(duration, _)| !duration.is_zero())
            .map(|(duration, _)| {
                let timeout_cancellation = cancellation.clone();
                let run_time_exhausted = run_time_exhausted.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(duration).await;
                    run_time_exhausted.store(true, Ordering::Release);
                    timeout_cancellation.cancel_all();
                })
            });
        let result = if preflight_exhaustion.is_some() {
            None
        } else {
            Some(run(cancellation, queue).await)
        };
        if let Some(context) = completion {
            context.agent.lock().await.defer_goal_finalization = false;
        }
        if let Some(timeout_task) = timeout_task {
            timeout_task.abort();
        }
        let final_active_run_ms = match finish_session_timing(budget, session_id).await {
            Ok(active_run_ms) => active_run_ms,
            Err(err) => {
                finish_task_after_persistence_failure(budget, task_run_id, &err).await;
                block_goal_after_failure(
                    completion,
                    explicit_goal.as_ref(),
                    "Session timing could not be persisted.",
                )
                .await;
                return Err(persistence_failed(&err));
            }
        };
        let timeout_exhaustion = selected_timeout.map(|(_, exhaustion)| {
            refresh_session_time_exhaustion(exhaustion, final_active_run_ms)
        });
        if let Err(err) = attach_task_episode(budget, task_run_id, completion).await {
            tracing::warn!(error = %format!("{err:#}"), "failed to attach task episode");
        }
        let mut outcome = if let Some(exhaustion) = preflight_exhaustion {
            AgentRunOutcome::BudgetExhausted(refresh_session_time_exhaustion(
                exhaustion,
                final_active_run_ms,
            ))
        } else if run_time_exhausted.load(Ordering::Acquire) {
            AgentRunOutcome::BudgetExhausted(timeout_exhaustion.unwrap_or(
                RunBudgetExhaustion::RunTime {
                    limit_seconds: max_run_duration.map_or(1, |duration| duration.as_secs().max(1)),
                },
            ))
        } else {
            let failure = RunFailure {
                budget,
                completion,
                task_run_id,
                goal: explicit_goal.as_ref(),
            };
            match result {
                Some(result) => failure.classify(result).await?,
                None => {
                    return Err(failure
                        .fail(
                            TaskTerminalReasonCode::ExecutionFailure,
                            "Agent run did not produce a result.",
                        )
                        .await);
                }
            }
        };
        let mut completion_report = None;
        if let (Some(context), Some(baseline)) = (completion, completion_baseline)
            && let Some(report) = build_completion_report(
                context,
                baseline,
                &outcome,
                budget,
                session_id,
                final_active_run_ms,
            )
            .await
        {
            apply_completion_report_status(&mut outcome, report.status);
            completion_report = Some(report);
        }
        persist_task_timing(budget, completion, task_run_id).await;
        if let Err(err) =
            finish_task_for_outcome(budget, task_run_id, &outcome, completion_report.as_ref()).await
        {
            block_goal_after_failure(
                completion,
                explicit_goal.as_ref(),
                "Task outcome could not be persisted.",
            )
            .await;
            return Err(persistence_failed(&err));
        }
        let exhaustion = match &outcome {
            AgentRunOutcome::BudgetExhausted(reason) => Some(*reason),
            _ => None,
        };
        if let (Some(goal), Some(context), Some(report)) = (
            explicit_goal.as_ref(),
            completion,
            completion_report.as_ref(),
        ) {
            let (state, reason) = crate::goal::terminal_from_completion_guarded(
                report.status,
                exhaustion,
                report.completion_guard.as_ref(),
            );
            let service = context.agent.lock().await.goal.clone();
            service
                .transition_for_run(goal, state, reason.as_deref())
                .await
                .map_err(|error| UiError::new("Goal persistence failed", format!("{error:#}")))?;
        }
        if let Some(report) = completion_report {
            if let (Some(runtime), Some(timing)) = (budget, session_timing)
                && let Err(error) = runtime
                    .storage
                    .mark_session_termination(
                        timing.session_id,
                        report.status.session_status(),
                        exhaustion,
                    )
                    .await
            {
                tracing::warn!(%error, "failed to persist completion report status");
            }
            let _ = sender.send(RuntimeEvent::CompletionReport(Box::new(report)));
        }
        Ok(outcome)
    }
}

/// What a failed run must close out before it reports the failure.
struct RunFailure<'a> {
    budget: Option<&'a SessionRuntimeBudget>,
    completion: Option<&'a CompletionRunContext>,
    task_run_id: Option<TaskRunId>,
    goal: Option<&'a GoalRunLease>,
}

impl RunFailure<'_> {
    /// Map the run future's result to an outcome; a non-budget error ends the
    /// task run as failed.
    async fn classify(
        &self,
        result: anyhow::Result<AgentRunResult>,
    ) -> Result<AgentRunOutcome, UiError> {
        match result {
            Ok(AgentRunResult::Completed(_)) => Ok(AgentRunOutcome::Completed),
            Ok(AgentRunResult::Incomplete { failure, .. }) => {
                Ok(AgentRunOutcome::Incomplete(failure))
            }
            Ok(AgentRunResult::Interrupted(_)) => Ok(AgentRunOutcome::Interrupted),
            Ok(AgentRunResult::Waiting(reason)) => Ok(AgentRunOutcome::Waiting(reason)),
            Err(err) => {
                if let Some(exhaustion) = err.downcast_ref::<RunBudgetExhaustion>().copied() {
                    return Ok(AgentRunOutcome::BudgetExhausted(exhaustion));
                }
                let code = if err
                    .downcast_ref::<crate::provider::ProviderFailure>()
                    .is_some()
                {
                    TaskTerminalReasonCode::ProviderFailure
                } else {
                    TaskTerminalReasonCode::ExecutionFailure
                };
                let detail = crate::provider::agent_failure_detail(&err);
                Err(self.fail(code, &detail).await)
            }
        }
    }

    /// Record a terminal failure and block the goal it ran for.
    ///
    /// A run that fails before reaching its own checkpoint still has to account
    /// for the intervals it opened: the next dispatch re-anchors the ledger and
    /// clears them, so an unrecorded failure loses them instead of deferring
    /// them. The intervals land before the task row does.
    async fn fail(&self, code: TaskTerminalReasonCode, detail: &str) -> UiError {
        persist_task_timing(self.budget, self.completion, self.task_run_id).await;
        if let Err(err) = finish_task_run(
            self.budget,
            self.task_run_id,
            TaskOutcome::Failed,
            Some(TaskTerminalReason::new(code, detail)),
        )
        .await
        {
            tracing::warn!(error = %format!("{err:#}"), "failed to persist agent task failure");
        }
        block_goal_after_failure(self.completion, self.goal, detail).await;
        UiError::new("Agent failed", detail)
    }
}
