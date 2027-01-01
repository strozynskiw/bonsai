//! Completion classification, durable evidence and final headless publication.
use std::sync::Arc;
use std::time::Instant;

use super::{
    CancelReason, ClassifiedRun, ExecutedRun, HeadlessError, HeadlessFinalOutput, HeadlessRun,
    HeadlessRunOutcome, HeadlessStatus, HeadlessTiming, HeadlessUsage, RunAdmission, RunDelivery,
    classify_headless_status, fire_headless_wake_subscriptions, fire_session_end_hooks,
    headless_task_conclusion, managed, mark_headless_session_status, output_schema,
    persist_headless_snapshots, run_local_last, timing_summary,
};
use crate::agent::AgentRunResult;
use crate::output::OutputSink;
use crate::run_budget::RunBudgetExhaustion;
use crate::runtime::RuntimeCore;
use crate::runtime::run_session::TaskConclusion;
use crate::storage::{
    SessionId, SessionStatus, Storage, TaskOutcome, TaskRunId, TaskTerminalReason,
    TaskTerminalReasonCode,
};

enum FailureContext {
    Agent,
    Nonterminal,
}

struct FinalDelivery {
    runtime: RuntimeCore,
    sink: Arc<super::HeadlessSink>,
    session_id: SessionId,
    transcript_prefix: Arc<[crate::protocol::TranscriptItem]>,
    output: HeadlessFinalOutput,
}

impl HeadlessRun {
    pub(super) async fn report(
        self,
        admission: &RunAdmission,
        executed: ExecutedRun,
    ) -> Result<HeadlessRunOutcome, HeadlessError> {
        let managed::ManagedAttempts {
            result,
            checks,
            retries,
            answer,
        } = executed.attempts;
        let mut classified = self
            .classify_result(admission.task_run_id, result, executed.cancel_reason)
            .await?;
        if let Some(reason) = executed.tail.exhaustion {
            classified.budget_exhaustion = Some(reason);
        }
        if let Some(reason) = classified.budget_exhaustion {
            self.sink.status(&format!(
                "Budget exhausted: {reason}. Partial work and session state were preserved."
            ));
        }
        let delivery = self
            .build_output(
                admission,
                RunDelivery {
                    classified,
                    checks,
                    retries,
                    answer,
                    tail: executed.tail,
                },
            )
            .await?;
        delivery.deliver().await
    }

    async fn classify_result(
        &self,
        task: TaskRunId,
        result: anyhow::Result<AgentRunResult>,
        cancel_reason: Option<CancelReason>,
    ) -> Result<ClassifiedRun, HeadlessError> {
        let (status, output, budget_exhaustion, completion_failure) = match result {
            Ok(AgentRunResult::Completed(output)) => {
                (HeadlessStatus::Completed, output, None, None)
            }
            Ok(AgentRunResult::Incomplete { output, failure }) => (
                match failure.outcome {
                    crate::agent::CompletionFailureOutcome::Unverified => {
                        HeadlessStatus::Unverified
                    }
                    crate::agent::CompletionFailureOutcome::Blocked => HeadlessStatus::Blocked,
                    crate::agent::CompletionFailureOutcome::Failed => HeadlessStatus::Failed,
                    crate::agent::CompletionFailureOutcome::Cancelled => {
                        HeadlessStatus::Interrupted
                    }
                },
                output,
                None,
                Some(failure),
            ),
            Ok(AgentRunResult::Interrupted(output)) => {
                match cancel_reason.unwrap_or(CancelReason::Interrupted) {
                    CancelReason::BudgetExhausted(reason) => {
                        (HeadlessStatus::BudgetExhausted, output, Some(reason), None)
                    }
                    reason => (reason.status(), output, None, None),
                }
            }
            Ok(AgentRunResult::Waiting(reason)) => {
                let detail = format!("headless agent entered nonterminal wait state: {reason:?}");
                return Err(self
                    .persist_run_failure(
                        task,
                        TaskTerminalReasonCode::ExecutionFailure,
                        detail,
                        FailureContext::Nonterminal,
                    )
                    .await);
            }
            Err(error) => {
                if let Some(reason) = error.downcast_ref::<RunBudgetExhaustion>().copied() {
                    (
                        HeadlessStatus::BudgetExhausted,
                        String::new(),
                        Some(reason),
                        None,
                    )
                } else {
                    let code = if error
                        .downcast_ref::<crate::provider::ProviderFailure>()
                        .is_some()
                    {
                        TaskTerminalReasonCode::ProviderFailure
                    } else {
                        TaskTerminalReasonCode::ExecutionFailure
                    };
                    return Err(self
                        .persist_run_failure(
                            task,
                            code,
                            crate::provider::agent_failure_detail(&error),
                            FailureContext::Agent,
                        )
                        .await);
                }
            }
        };
        Ok(ClassifiedRun {
            status,
            output,
            budget_exhaustion,
            completion_failure,
        })
    }

    async fn persist_run_failure(
        &self,
        task: TaskRunId,
        code: TaskTerminalReasonCode,
        detail: String,
        context: FailureContext,
    ) -> HeadlessError {
        let core = &self.prepared.runtime;
        let task_result = core
            .run_session
            .complete(
                task,
                Some(core.agent.take_timing_checkpoint()),
                TaskConclusion {
                    outcome: TaskOutcome::Failed,
                    reason: Some(TaskTerminalReason::new(code, &detail)),
                },
            )
            .await;
        let snapshot_result = persist_headless_snapshots(
            &core.storage,
            self.prepared.current_session_id,
            &core.agent,
            &self.sink,
            &core.todo_store,
            &core.plan_store,
            &self.prepared.transcript_prefix,
        )
        .await;
        finish_session(
            core,
            self.prepared.current_session_id,
            SessionStatus::Failed,
            None,
        )
        .await;
        let prefix = match context {
            FailureContext::Agent => std::borrow::Cow::Owned(format!("agent failed: {detail}")),
            FailureContext::Nonterminal => std::borrow::Cow::Borrowed(detail.as_str()),
        };
        if let Err(error) = snapshot_result {
            return HeadlessError::Runtime(anyhow::anyhow!(
                "{prefix}; session persistence also failed: {error:#}"
            ));
        }
        if let Err(error) = task_result {
            return HeadlessError::Runtime(anyhow::anyhow!(
                "{prefix}; task outcome persistence also failed: {error:#}"
            ));
        }
        HeadlessError::Runtime(anyhow::anyhow!(detail))
    }

    async fn build_output(
        mut self,
        admission: &RunAdmission,
        delivery: RunDelivery,
    ) -> Result<FinalDelivery, HeadlessError> {
        let RunDelivery {
            classified,
            checks,
            retries,
            answer,
            tail,
        } = delivery;
        let ClassifiedRun {
            status,
            output,
            budget_exhaustion,
            completion_failure,
        } = classified;
        let core = &mut self.prepared.runtime;
        let baseline = admission.evidence_baseline;
        core.agent
            .revalidate_verification_for_delivery(baseline.verification_runs)
            .await;
        let usage = core.agent.usage_totals();
        let verification = core
            .agent
            .delivery_verification(baseline.verification_runs)
            .cloned();
        let review = run_local_last(core.agent.self_review_runs(), baseline.self_review_runs);
        let evidence = self.sink.completion_evidence();
        let completion_guard = core.agent.completion_guard_trace();
        let status = classify_headless_status(
            status,
            &evidence,
            verification.as_ref(),
            completion_guard.as_ref(),
        );
        let (structured_output, wrong_answer) = match answer {
            Some(Ok(answer)) => (Some(answer), None),
            Some(Err(problems)) => (None, Some(output_schema::failure_detail(&problems))),
            None => (None, None),
        };
        // The caller cannot use an answer in another shape.
        let status = match status {
            HeadlessStatus::Completed | HeadlessStatus::Unverified if wrong_answer.is_some() => {
                HeadlessStatus::Failed
            }
            status => status,
        };
        let (status, managed) =
            managed::final_outcome(status, &self.config.managed, &checks, retries, &output);
        let managed_detail = match (checks.failure_detail(), wrong_answer) {
            (Some(checks), Some(answer)) => Some(format!("{checks}; {answer}")),
            (checks, answer) => checks.or(answer),
        };
        let decisions = authorization_decisions(
            &core.storage,
            self.prepared.current_session_id,
            baseline.authorization_decision_id,
        )
        .await;
        let report = crate::completion_report::CompletionReport::from_evidence(
            status.completion_status(),
            evidence,
            crate::completion_report::CompletionSessionEvidence {
                completion_guard,
                verification: verification.clone(),
                review,
                authorization_decisions: &decisions,
                usage,
                session_budget: core
                    .agent
                    .session_budget_usage()
                    .with_session_wall_ms(tail.active_run_ms),
                budget_exhaustion,
            },
        );
        let conclusion = headless_task_conclusion(
            status,
            budget_exhaustion,
            &report,
            managed_detail.as_deref().or(completion_failure
                .as_ref()
                .map(crate::agent::CompletionGuardFailure::compact_detail)),
        );
        let finished = core
            .run_session
            .complete(
                admission.task_run_id,
                Some(core.agent.take_timing_checkpoint()),
                conclusion,
            )
            .await?;
        let task_outcome = finished.outcome.ok_or_else(|| {
            HeadlessError::Runtime(anyhow::anyhow!(
                "headless task {} remained active after terminalization",
                finished.id
            ))
        })?;
        let timing = task_timing(&core.storage, finished.id, &self.sink).await;
        let final_output = HeadlessFinalOutput {
            status,
            session_lifecycle: status.storage_status().as_db_str().to_string(),
            task_outcome,
            task_terminal_reason: finished.terminal_reason,
            output,
            structured_output,
            provider: self.prepared.selection.provider,
            model: self.prepared.selection.model,
            session_id: self.prepared.current_session_id.as_i64(),
            usage: HeadlessUsage::from_totals(usage),
            persistence_duration_ms: 0,
            budget_exhaustion,
            verification,
            completion_report: report,
            timing: timing.as_ref().map(HeadlessTiming::from),
            managed,
        };
        Ok(FinalDelivery {
            runtime: self.prepared.runtime,
            sink: self.sink,
            session_id: self.prepared.current_session_id,
            transcript_prefix: self.prepared.transcript_prefix,
            output: final_output,
        })
    }
}

impl FinalDelivery {
    async fn deliver(mut self) -> Result<HeadlessRunOutcome, HeadlessError> {
        self.sink
            .record_completion_report(&self.output.completion_report);
        let started = Instant::now();
        if let Err(error) = persist_headless_snapshots(
            &self.runtime.storage,
            self.session_id,
            &self.runtime.agent,
            &self.sink,
            &self.runtime.todo_store,
            &self.runtime.plan_store,
            &self.transcript_prefix,
        )
        .await
        {
            finish_session(
                &self.runtime,
                self.session_id,
                SessionStatus::Failed,
                self.output.budget_exhaustion,
            )
            .await;
            return Err(HeadlessError::Runtime(error));
        }
        self.output.persistence_duration_ms =
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut outcome = HeadlessRunOutcome::from_status(self.output.status, self.session_id);
        if let Some(managed) = self.output.managed.as_ref() {
            outcome = outcome.with_exit_code(managed.exit_code);
        }
        finish_session(
            &self.runtime,
            self.session_id,
            self.output.status.storage_status(),
            self.output.budget_exhaustion,
        )
        .await;
        self.sink.finish(&self.output)?;
        Ok(outcome)
    }
}

async fn finish_session(
    core: &RuntimeCore,
    id: SessionId,
    status: SessionStatus,
    exhaustion: Option<RunBudgetExhaustion>,
) {
    fire_session_end_hooks(&core.hooks, id).await;
    fire_headless_wake_subscriptions(&core.peer_bus).await;
    mark_headless_session_status(&core.storage, id, status, exhaustion).await;
}

async fn task_timing(
    storage: &Storage,
    task: TaskRunId,
    sink: &super::HeadlessSink,
) -> Option<crate::storage::TaskRunTiming> {
    match storage.task_run_timing(task).await {
        Ok(timing) => {
            if let Some(timing) = timing.as_ref() {
                sink.status(&timing_summary(timing));
            }
            timing
        }
        Err(error) => {
            tracing::warn!(task_run_id = %task, error = %format!("{error:#}"), "failed to load headless task timing");
            None
        }
    }
}

async fn authorization_decisions(
    storage: &Storage,
    id: SessionId,
    baseline: Option<i64>,
) -> Vec<crate::storage::AuthorizationDecisionRecord> {
    let Some(baseline) = baseline else {
        return Vec::new();
    };
    match storage.recent_authorization_decisions(id, 500).await {
        Ok(decisions) => decisions
            .into_iter()
            .filter(|record| record.id > baseline)
            .collect(),
        Err(error) => {
            tracing::warn!(session_id = %id, error = %format!("{error:#}"), "failed to load authorization evidence for completion report");
            Vec::new()
        }
    }
}
