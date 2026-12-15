use super::super::{
    apply_completion_report_status, block_goal_after_failure, build_completion_report,
    finish_task_for_outcome,
};
use super::{AdmittedRun, FinishedRun, RunFailure, persistence_failed};
use crate::completion_report::CompletionReport;
use crate::run_budget::{RunBudgetExhaustion, refresh_session_time_exhaustion};
use crate::storage::TaskTerminalReasonCode;
use crate::tui::event::RunEvent;
use crate::tui::event::{AgentRunOutcome, RuntimeEvent, UiError};

impl AdmittedRun {
    pub(super) async fn complete(self, finished: FinishedRun) -> Result<AgentRunOutcome, UiError> {
        let active_ms = finished.active_ms;
        let mut outcome = self.classify(finished).await?;
        let report = self.build_report(&mut outcome, active_ms).await;
        if let Err(error) = finish_task_for_outcome(
            self.context.budget.as_ref(),
            self.task_run_id,
            self.context.completion.as_ref(),
            &outcome,
            report.as_ref(),
        )
        .await
        {
            block_goal_after_failure(
                self.context.completion.as_ref(),
                self.goal.as_ref(),
                "Task outcome could not be persisted.",
            )
            .await;
            return Err(persistence_failed(&error));
        }
        let exhaustion = match &outcome {
            AgentRunOutcome::BudgetExhausted(reason) => Some(*reason),
            _ => None,
        };
        self.finish_goal(report.as_ref(), exhaustion).await?;
        if let Some(report) = report {
            self.publish_report(report, exhaustion).await;
        }
        Ok(outcome)
    }

    async fn classify(&self, finished: FinishedRun) -> Result<AgentRunOutcome, UiError> {
        if let Some(reason) = self.timeout.preflight() {
            return Ok(AgentRunOutcome::BudgetExhausted(
                refresh_session_time_exhaustion(reason, finished.active_ms),
            ));
        }
        if finished.deadline.expired() {
            let reason = self
                .timeout
                .exhaustion()
                .map(|reason| refresh_session_time_exhaustion(reason, finished.active_ms))
                .unwrap_or(RunBudgetExhaustion::RunTime {
                    limit_seconds: self
                        .context
                        .max_run_duration
                        .map_or(1, |duration| duration.as_secs().max(1)),
                });
            return Ok(AgentRunOutcome::BudgetExhausted(reason));
        }
        let failure = RunFailure {
            budget: self.context.budget.as_ref(),
            completion: self.context.completion.as_ref(),
            task_run_id: self.task_run_id,
            goal: self.goal.as_ref(),
        };
        match finished.result {
            Some(result) => failure.classify(result).await,
            None => Err(failure
                .fail(
                    TaskTerminalReasonCode::ExecutionFailure,
                    "Agent run did not produce a result.",
                )
                .await),
        }
    }

    async fn build_report(
        &self,
        outcome: &mut AgentRunOutcome,
        active_ms: u64,
    ) -> Option<CompletionReport> {
        let context = self.context.completion.as_ref()?;
        let baseline = self.baseline?;
        let report = build_completion_report(
            context,
            baseline,
            outcome,
            self.context.budget.as_ref(),
            self.timing.map(|timing| timing.session_id),
            active_ms,
        )
        .await?;
        apply_completion_report_status(outcome, report.status);
        Some(report)
    }

    async fn finish_goal(
        &self,
        report: Option<&CompletionReport>,
        exhaustion: Option<RunBudgetExhaustion>,
    ) -> Result<(), UiError> {
        if let (Some(goal), Some(context), Some(report)) =
            (self.goal.as_ref(), self.context.completion.as_ref(), report)
        {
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
        Ok(())
    }

    async fn publish_report(
        &self,
        report: CompletionReport,
        exhaustion: Option<RunBudgetExhaustion>,
    ) {
        if let (Some(runtime), Some(timing)) = (self.context.budget.as_ref(), self.timing)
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
        let _ = self
            .context
            .sender
            .send(RuntimeEvent::Run(RunEvent::CompletionReport(Box::new(
                report,
            ))));
    }
}
