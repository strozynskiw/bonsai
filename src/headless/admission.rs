//! Durable task admission for the noninteractive adapter.
use super::{
    HeadlessError, HeadlessEvidenceBaseline, HeadlessRun, RunAdmission,
    fire_headless_wake_subscriptions, fire_session_end_hooks, mark_headless_session_status,
};
use crate::runtime::run_session::{RunLimits, RunRequest, TaskConclusion, TaskRequest};
use crate::storage::{
    SessionStatus, TaskOutcome, TaskRunId, TaskTerminalReason, TaskTerminalReasonCode,
};
use crate::task_intent::TaskPromptKind;
use anyhow::Context;
use tokio_util::sync::CancellationToken;

enum AdmissionFailure {
    Verification(String),
    Activity(anyhow::Error),
}

impl AdmissionFailure {
    fn reason(&self) -> TaskTerminalReason {
        match self {
            Self::Verification(message) => {
                TaskTerminalReason::new(TaskTerminalReasonCode::VerificationFailure, message)
            }
            Self::Activity(error) => TaskTerminalReason::new(
                TaskTerminalReasonCode::ExecutionFailure,
                &format!("Failed to start session activity: {error:#}"),
            ),
        }
    }

    fn context(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Verification(message) => std::borrow::Cow::Borrowed(message),
            Self::Activity(error) => {
                std::borrow::Cow::Owned(format!("failed to start session activity: {error:#}"))
            }
        }
    }

    fn into_error(self) -> HeadlessError {
        match self {
            Self::Verification(message) => HeadlessError::Runtime(anyhow::anyhow!(message)),
            Self::Activity(error) => HeadlessError::Runtime(error),
        }
    }
}

impl HeadlessRun {
    pub(super) async fn admit(&self) -> Result<RunAdmission, HeadlessError> {
        let prepared = &self.prepared;
        let core = &prepared.runtime;
        let task = if TaskPromptKind::classify(&prepared.prompt).is_continuation() {
            TaskRequest::ContinueLatestOrStart(prepared.prompt.clone())
        } else {
            TaskRequest::Start(prepared.prompt.clone())
        };
        let task_run_id = core
            .run_session
            .start_task(prepared.current_session_id, task)
            .await?
            .context("admitted headless prompt did not create a task")?;
        let verification = match crate::verification::resolve_slash_command(
            &prepared.prompt,
            &prepared.project_root,
            &core.agent.config().verification,
        ) {
            Ok(workflow) => workflow,
            Err(message) => {
                return Err(self
                    .admission_failed(task_run_id, AdmissionFailure::Verification(message))
                    .await);
            }
        };
        let evidence_baseline = HeadlessEvidenceBaseline::capture(
            &core.agent,
            &core.storage,
            prepared.current_session_id,
        )
        .await;
        let limits = RunLimits::from_budget(core.run_budget).with_timeout(self.config.timeout);
        let cancellation = CancellationToken::new();
        let lease = match core
            .run_session
            .begin(RunRequest {
                session_id: prepared.current_session_id,
                limits,
                cancellation: cancellation.clone().into(),
                keep_alive: None,
            })
            .await
        {
            Ok(lease) => lease,
            Err(error) => {
                return Err(self
                    .admission_failed(task_run_id, AdmissionFailure::Activity(error))
                    .await);
            }
        };
        Ok(RunAdmission {
            task_run_id,
            verification,
            evidence_baseline,
            lease,
            cancellation,
            limits,
        })
    }

    async fn admission_failed(&self, task: TaskRunId, failure: AdmissionFailure) -> HeadlessError {
        let core = &self.prepared.runtime;
        let task_result = core
            .run_session
            .settle(
                task,
                TaskConclusion {
                    outcome: TaskOutcome::Failed,
                    reason: Some(failure.reason()),
                },
            )
            .await;
        fire_session_end_hooks(&core.hooks, self.prepared.current_session_id).await;
        fire_headless_wake_subscriptions(&core.peer_bus).await;
        mark_headless_session_status(
            &core.storage,
            self.prepared.current_session_id,
            SessionStatus::Failed,
            None,
        )
        .await;
        match task_result {
            Ok(_) => failure.into_error(),
            Err(task_error) => HeadlessError::Runtime(anyhow::anyhow!(
                "{}; task outcome persistence also failed: {task_error:#}",
                failure.context()
            )),
        }
    }
}
