use anyhow::{Context, Result};

use super::{TurnAdmission, TurnBaseline, TurnExecution, TurnInput};
use crate::output::OutputSink;
use crate::runtime::run_session::{RunKeepAlive, RunLimits, RunRequest, TaskRequest};

impl TurnExecution<'_> {
    pub(super) async fn admit(
        &mut self,
        input: &TurnInput,
        keep_alive: RunKeepAlive,
    ) -> Result<TurnAdmission> {
        let task = match self.turn.goal {
            Some(goal) => TaskRequest::ExplicitGoal {
                id: goal.record.id.clone(),
                objective: goal.record.objective.clone(),
            },
            None => TaskRequest::Start(
                if self.turn.prompt.trim().is_empty()
                    && matches!(input, TurnInput::Images(_) | TurnInput::Resume(_))
                {
                    super::IMAGE_MESSAGE.to_owned()
                } else {
                    self.turn.prompt.to_owned()
                },
            ),
        };
        let task = self
            .core
            .run_session
            .start_task(self.id, task)
            .await?
            .context("admitted server prompt did not create a task")?;
        let lease = self
            .core
            .run_session
            .begin(RunRequest {
                session_id: self.id,
                limits: RunLimits::from_budget(self.core.run_budget),
                cancellation: self.cancel.clone().into(),
                keep_alive: Some(keep_alive),
            })
            .await?;
        let timing = lease.start();
        let timeout = timing.timeout;
        let deadline = timeout.arm(self.cancel.clone().into());
        let baseline = TurnBaseline {
            verification: self.core.agent.verification_runs().len(),
            review: self.core.agent.self_review_runs().len(),
            authorization: self
                .storage
                .recent_authorization_decisions(self.id, 1)
                .await?
                .first()
                .map(|record| record.id)
                .unwrap_or(0),
        };
        self.sink.begin_completion_run();
        timing.install(&mut self.core.agent);
        if self.turn.goal.is_some() {
            *self
                .goal_clock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(super::super::LiveGoalRun {
                    task_id: task,
                    started_at: std::time::Instant::now(),
                });
        }
        Ok(TurnAdmission {
            task,
            lease,
            timeout,
            deadline,
            baseline,
        })
    }
}
