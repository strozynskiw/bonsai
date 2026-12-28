use super::super::{
    attach_task_episode, block_goal_after_failure, finish_session_timing,
    finish_task_after_persistence_failure,
};
use super::{AdmittedRun, FinishedRun, persistence_failed};
use crate::agent::AgentRunResult;
use crate::runtime::run_session::RunDeadline;
use crate::tui::event::UiError;

impl AdmittedRun {
    // A task can outlive its terminal. Commit the new usage before publishing
    // an outcome, even when the last response was interrupted. The next frame
    // may never arrive.
    async fn finish_accounting(&mut self) -> anyhow::Result<u64> {
        let active_ms = finish_session_timing(self.lease.as_mut()).await?;
        if let (Some(runtime), Some(context), Some(timing), Some(baseline)) = (
            &self.context.budget,
            &self.context.completion,
            self.timing,
            self.baseline,
        ) {
            let (totals, turns, start) = {
                let agent = context.agent.lock().await;
                (
                    agent.usage_totals(),
                    agent.shared_usage_turns(),
                    baseline.usage.start(&agent),
                )
            };
            let current = &turns[start..];
            if !current.is_empty() {
                let ticket =
                    crate::persistence::SnapshotTicket::new(&runtime.storage, timing.session_id);
                ticket
                    .lock_required()
                    .await
                    .persist_usage_checkpoint(totals, current)
                    .await?;
            }
        }
        Ok(active_ms)
    }

    pub(super) async fn finish_execution(
        &mut self,
        result: Option<anyhow::Result<AgentRunResult>>,
        deadline: RunDeadline,
    ) -> Result<FinishedRun, UiError> {
        deadline.stop();
        let active_ms = match self.finish_accounting().await {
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
                    "Session timing or usage could not be persisted.",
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
