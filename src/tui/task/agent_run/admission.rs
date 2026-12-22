use crate::tui::event::RunEvent;
use std::sync::Arc;

use super::super::{
    apply_run_model, begin_session_timing, begin_task_run, block_goal_after_failure,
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
        retry: Option<&crate::model_role::ModelShortcutSelection>,
    ) -> Result<(), UiError> {
        let Some(deps) = deps else {
            return if retry.is_some() {
                Err(UiError::new(
                    "Cannot retry",
                    "Model selection is unavailable.",
                ))
            } else {
                Ok(())
            };
        };
        let Some(selection) = apply_run_model(deps, persona, retry)
            .await
            .map_err(|err| persistence_failed(&err))?
        else {
            return Ok(());
        };
        if let Some(shortcut) = retry {
            if let Some(runtime) = &self.budget
                && let Some(id) = *runtime.active_session_id.lock().await
                && let Err(err) = runtime
                    .storage
                    .set_session_run_selection(
                        id,
                        &selection.provider,
                        &selection.model,
                        selection.reasoning,
                    )
                    .await
            {
                tracing::warn!(%err, "failed to persist retry model on active session");
            }
            if let Some(context) = &self.completion {
                context.sink.transient_status(&format!(
                    "Retry model set to {} ({}, reasoning: {}).",
                    selection.model,
                    shortcut.key.as_command(),
                    selection.reasoning
                ));
            }
        }
        let _ = self
            .sender
            .send(RuntimeEvent::Run(RunEvent::PersonaModelApplied(Box::new(
                selection,
            ))));
        Ok(())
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
