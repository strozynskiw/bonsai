//! One spawned agent run, from persona-model selection to the final
//! `AgentFinished` event.
//!
//! Admission, execution and completion retain their shared context while
//! [`AgentRunJob::run_to_end`] reports the outcome exactly once.

use crate::tui::event::RunEvent;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::agent::{AgentRunResult, QueuedUserMessageCommand, RunCancellation};
use crate::goal::GoalRunLease;
use crate::run_budget::RunBudgetExhaustion;
use crate::runtime::run_session::{RunDeadline, RunLease, RunStart, RunTimeout};
use crate::storage::{TaskOutcome, TaskRunId, TaskTerminalReason, TaskTerminalReasonCode};
use crate::tui::event::{AgentRunOutcome, RuntimeEvent, UiError};

use super::{
    CompletionEvidenceBaseline, CompletionRunContext, PersonaModelDeps, SessionRuntimeBudget,
    TaskRunIntent, block_goal_after_failure, finish_task_run,
};

mod admission;
mod completion;
mod execution;

struct RunContext {
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    max_run_duration: Option<Duration>,
    budget: Option<SessionRuntimeBudget>,
    completion: Option<CompletionRunContext>,
}

struct AdmittedRun {
    context: RunContext,
    task_run_id: Option<TaskRunId>,
    goal: Option<GoalRunLease>,
    lease: Option<RunLease>,
    timing: Option<RunStart>,
    baseline: Option<CompletionEvidenceBaseline>,
    timeout: RunTimeout,
}

struct FinishedRun {
    result: Option<anyhow::Result<AgentRunResult>>,
    deadline: RunDeadline,
    active_ms: u64,
}

/// Everything one agent run needs, moved into its spawned task.
pub(super) struct AgentRunJob<F> {
    pub(super) sender: mpsc::UnboundedSender<RuntimeEvent>,
    pub(super) max_run_duration: Option<Duration>,
    pub(super) budget: Option<SessionRuntimeBudget>,
    pub(super) persona_model_deps: Option<PersonaModelDeps>,
    pub(super) persona: crate::agent::ActivePersona,
    pub(super) retry_model: Option<Box<crate::model_role::ModelShortcutSelection>>,
    pub(super) intent: TaskRunIntent,
    pub(super) completion: Option<CompletionRunContext>,
    /// Published as soon as the task row exists, so the controller can report
    /// the live run's id while it is still running.
    pub(super) task_run_id: Arc<tokio::sync::Mutex<Option<TaskRunId>>>,
    pub(super) cancellation: RunCancellation,
    pub(super) queue: mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
    pub(super) run: F,
}

fn admission_failed(error: &anyhow::Error) -> UiError {
    // Admission also resolves the user's model. Keep provider recovery hints.
    if error.is::<sqlx::Error>() {
        UiError::session_save_failed()
    } else {
        UiError::new(
            "Could not start task",
            crate::provider::agent_failure_detail(error),
        )
    }
}

impl<F, Fut> AgentRunJob<F>
where
    F: FnOnce(
        RunCancellation,
        mpsc::UnboundedReceiver<QueuedUserMessageCommand>,
        Option<crate::goal::GoalRunLease>,
    ) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<AgentRunResult>>,
{
    /// Run the job and send its single `AgentFinished` event.
    pub(super) async fn run_to_end(self) {
        let sender = self.sender.clone();
        let finished = self.execute().await;
        let _ = sender.send(RuntimeEvent::Run(RunEvent::Finished(finished)));
    }

    async fn execute(self) -> Result<AgentRunOutcome, UiError> {
        let Self {
            sender,
            max_run_duration,
            budget,
            persona_model_deps,
            persona,
            retry_model,
            intent,
            completion,
            task_run_id,
            cancellation,
            queue,
            run,
        } = self;
        let context = RunContext {
            sender,
            max_run_duration,
            budget,
            completion,
        };
        context
            .select_model(
                persona_model_deps.as_ref(),
                &persona,
                retry_model.as_deref(),
            )
            .await?;
        let mut admitted = context
            .admit(intent, cancellation.clone(), &task_run_id)
            .await?;
        let deadline = admitted.timeout.arm(cancellation.clone());
        let result = if admitted.timeout.preflight().is_some() {
            None
        } else {
            Some(run(cancellation, queue, admitted.goal.clone()).await)
        };
        let finished = admitted.finish_execution(result, deadline).await?;
        admitted.complete(finished).await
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
                // This same detail is also written to the task and any active goal.
                let detail = if err.is::<sqlx::Error>() {
                    UiError::session_save_reason()
                } else {
                    crate::provider::agent_failure_detail(&err)
                };
                let mut error = self.fail(code, &detail).await;
                if err.is::<crate::provider::AfterToolResult>() {
                    error.title = UiError::AFTER_TOOLS.into();
                    error.detail.push_str("\n\nCheck the tool results above. Use /retry for an answer from those results without running tools again. Send a new instruction for more actions.");
                } else if err
                    .downcast_ref::<crate::provider::ProviderFailure>()
                    .is_some_and(crate::provider::ProviderFailure::rejected_input)
                {
                    error.title = UiError::INVALID_REQUEST.into();
                }
                Err(error)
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
        if let Err(err) = finish_task_run(
            self.budget,
            self.task_run_id,
            self.completion,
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
