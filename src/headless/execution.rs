//! Headless execution around the shared run lifetime and engine dispatch.
use super::{
    BACKGROUND_TASK_SHUTDOWN_TIMEOUT, ExecutedRun, HeadlessError, HeadlessRun, HeadlessRunOutcome,
    RunAdmission, spawn_cancellation_watchers, spawn_terminal_event_forwarder,
};

impl HeadlessRun {
    pub(super) async fn run(mut self) -> Result<HeadlessRunOutcome, HeadlessError> {
        if self.config.prompt_budget {
            let budget = self.prepared.runtime.agent.prompt_budget();
            let json = serde_json::to_string_pretty(&budget).map_err(anyhow::Error::from)?;
            println!("{json}");
            return Ok(HeadlessRunOutcome {
                exit_code: 0,
                session_id: Some(self.prepared.current_session_id),
            });
        }
        let mut admission = self.admit().await?;
        if self.prepared.runtime.agent.approval_level().is_ask() {
            self.sink.approval_notice();
        }
        let executed = self.execute_admitted(&mut admission).await?;
        self.report(&admission, executed).await
    }

    async fn execute_admitted(
        &mut self,
        admission: &mut RunAdmission,
    ) -> Result<ExecutedRun, HeadlessError> {
        let (terminal_stop, terminal_task) = spawn_terminal_event_forwarder(
            self.prepared.runtime.terminals.subscribe(),
            self.sink.clone(),
        );
        let timing = admission.lease.start();
        let (cancellation_task, cancel_reason) =
            spawn_cancellation_watchers(admission.cancellation.clone(), timing.timeout);
        self.sink.begin_completion_run();
        self.sink.user_message(&self.prepared.prompt);
        timing.install(&mut self.prepared.runtime.agent);
        let attempts = self.run_attempts(admission).await;
        cancellation_task.abort();
        let active_ms = admission.lease.finish_main().await?.active_run_ms;
        let core = &mut self.prepared.runtime;
        let tail = core
            .run_session
            .settle_detached(
                active_ms,
                admission.limits,
                BACKGROUND_TASK_SHUTDOWN_TIMEOUT,
                || core.agent.cancel_running_subagents(),
            )
            .await?;
        let _ = core.stop_processes(BACKGROUND_TASK_SHUTDOWN_TIMEOUT).await;
        let _ = terminal_stop.send(());
        let _ = terminal_task.await;
        self.attach_episode(admission.task_run_id).await;
        Ok(ExecutedRun {
            attempts,
            cancel_reason: cancel_reason.get().copied(),
            tail,
        })
    }

    async fn attach_episode(&self, task: crate::storage::TaskRunId) {
        let core = &self.prepared.runtime;
        if let Some(episode_seq) = core.agent.active_episode_seq()
            && let Err(error) = core
                .storage
                .attach_task_run_episode(task, episode_seq)
                .await
        {
            tracing::warn!(session_id = %self.prepared.current_session_id, task_run_id = %task,
                error = %format!("{error:#}"), "failed to attach headless task episode");
        }
    }
}
