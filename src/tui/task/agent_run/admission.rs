use crate::tui::event::RunEvent;
use std::sync::Arc;

use super::super::{
    apply_persona_model, begin_session_timing, begin_task_run, block_goal_after_failure,
    capture_completion_baseline, finish_session_timing,
};
use super::{
    AdmittedRun, PersonaModelDeps, RunContext, RunLease, TaskRunIntent, persistence_failed,
};
use crate::agent::{ActivePersona, RunCancellation};
use crate::runtime::run_session::RunLimits;
use crate::storage::TaskRunId;
use crate::tui::event::{RuntimeEvent, UiError};

impl RunContext {
    pub(super) async fn select_model(
        &self,
        deps: Option<&PersonaModelDeps>,
        persona: &ActivePersona,
    ) {
        // Every dispatch applies its persona's model before taking the run lock.
        if let Some(deps) = deps
            && let Some(selection) = apply_persona_model(deps, persona).await
        {
            let _ = self
                .sender
                .send(RuntimeEvent::Run(RunEvent::PersonaModelApplied(Box::new(
                    selection,
                ))));
        }
    }

    pub(super) async fn admit(
        self,
        intent: TaskRunIntent,
        cancellation: RunCancellation,
        published_task: &Arc<tokio::sync::Mutex<Option<TaskRunId>>>,
    ) -> Result<AdmittedRun, UiError> {
        let budget = self.budget.as_ref();
        let completion = self.completion.as_ref();
        let mut lease = begin_session_timing(budget, self.max_run_duration, cancellation)
            .await
            .map_err(|error| persistence_failed(&error))?;
        let timing = lease.as_ref().map(RunLease::start);
        let session_id = timing.map(|timing| timing.session_id);
        let goal = match completion {
            Some(context) => context.agent.lock().await.goal.active_run_lease().await,
            None => None,
        };
        let intent = goal
            .as_ref()
            .map_or(intent, |goal| TaskRunIntent::ExplicitGoal {
                id: goal.record.id.clone(),
                objective: goal.record.objective.clone(),
            });
        let task_run_id = match begin_task_run(budget, session_id, intent).await {
            Ok(task) => task,
            Err(error) => {
                let _ = finish_session_timing(lease.as_mut()).await;
                block_goal_after_failure(completion, goal.as_ref(), "Could not start the task.")
                    .await;
                return Err(persistence_failed(&error));
            }
        };
        *published_task.lock().await = task_run_id;
        // Install restored cumulative clocks before execution takes the agent;
        // a resumed run must not regain allowance or inherit prior intervals.
        if let Some(context) = completion {
            let mut agent = context.agent.lock().await;
            if let Some(timing) = timing {
                timing.install(&mut agent);
            } else {
                agent.begin_timing_run();
            }
            agent.defer_goal_finalization = goal.is_some();
        }
        let baseline = match completion {
            Some(context) => {
                context.sink.begin_completion_run();
                Some(capture_completion_baseline(context, budget, session_id).await)
            }
            None => None,
        };
        let timeout = timing
            .map(|timing| timing.timeout)
            .unwrap_or_else(|| RunLimits::new(self.max_run_duration, None).select(0));
        Ok(AdmittedRun {
            context: self,
            task_run_id,
            goal,
            lease,
            timing,
            baseline,
            timeout,
        })
    }
}
