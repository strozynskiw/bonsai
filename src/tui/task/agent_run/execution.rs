use super::super::{
    attach_task_episode, block_goal_after_failure, finish_session_timing,
    finish_task_after_persistence_failure,
};
use super::{AdmittedRun, FinishedRun, persistence_failed};
use crate::agent::AgentRunResult;
use crate::runtime::run_session::RunDeadline;
use crate::tui::event::UiError;

impl AdmittedRun {
    pub(super) async fn finish_execution(
        &mut self,
        result: Option<anyhow::Result<AgentRunResult>>,
        deadline: RunDeadline,
    ) -> Result<FinishedRun, UiError> {
        if let Some(context) = &self.context.completion {
            context.agent.lock().await.defer_goal_finalization = false;
        }
        deadline.stop();
        let active_ms = match finish_session_timing(self.lease.as_mut()).await {
            Ok(active_ms) => active_ms,
            Err(error) => {
                finish_task_after_persistence_failure(
                    self.context.budget.as_ref(),
                    self.task_run_id,
                    self.context.completion.as_ref(),
                    &error,
                )
                .await;
                block_goal_after_failure(
                    self.context.completion.as_ref(),
                    self.goal.as_ref(),
                    "Session timing could not be persisted.",
                )
                .await;
                return Err(persistence_failed(&error));
            }
        };
        if let Err(error) = attach_task_episode(
            self.context.budget.as_ref(),
            self.task_run_id,
            self.context.completion.as_ref(),
        )
        .await
        {
            tracing::warn!(error = %format!("{error:#}"), "failed to attach task episode");
        }
        Ok(FinishedRun {
            result,
            deadline,
            active_ms,
        })
    }
}
