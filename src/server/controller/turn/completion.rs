use anyhow::Result;
use tokio_util::sync::CancellationToken;

use super::{SettledTurn, TurnAdmission, TurnExecution};
use crate::agent::AgentRunResult;
use crate::completion_report::{CompletionReport, CompletionStatus};
use crate::output::OutputSink;
use crate::run_budget::RunBudgetExhaustion;
use crate::runtime::run_session::TaskConclusion;
use crate::storage::{TaskOutcome, TaskRunId, TaskTerminalReason, TaskTerminalReasonCode};

impl TurnExecution<'_> {
    async fn save_report(
        &self,
        admission: &TurnAdmission,
        settled: &SettledTurn,
    ) -> Result<CompletionReport> {
        let core = &*self.core;
        let sink = self.sink;
        let storage = self.storage;
        let id = self.id;
        let status = settled.status;
        let exhaustion = settled.exhaustion;
        let active_ms = settled.active_ms;
        {
            let plan = core.plan_store.lock().await;
            let todos = core.todo_store.lock().await;
            sink.domain_updated(&plan, todos.todos());
        }
        let evidence = sink.completion_evidence();
        let verification = core
            .agent
            .verification_runs()
            .get(admission.baseline.verification..)
            .and_then(|runs| runs.last())
            .cloned();
        let review = core
            .agent
            .self_review_runs()
            .get(admission.baseline.review..)
            .and_then(|runs| runs.last())
            .cloned();
        let status = crate::completion_report::classify_completion_status(
            status,
            &evidence,
            verification.as_ref(),
        );
        let decisions = storage
            .recent_authorization_decisions(id, 500)
            .await?
            .into_iter()
            .filter(|decision| decision.id > admission.baseline.authorization)
            .collect::<Vec<_>>();
        let report = crate::completion_report::CompletionReport::from_evidence(
            status,
            evidence,
            crate::completion_report::CompletionSessionEvidence {
                completion_guard: core.agent.completion_guard_trace(),
                verification,
                review,
                authorization_decisions: &decisions,
                usage: core.agent.usage_totals(),
                session_budget: core
                    .agent
                    .session_budget_usage()
                    .with_session_wall_ms(active_ms),
                budget_exhaustion: exhaustion,
            },
        );
        self.persist_report(settled, &report).await?;
        Ok(report)
    }

    pub(super) async fn complete(
        &self,
        admission: &TurnAdmission,
        settled: SettledTurn,
    ) -> Result<CompletionStatus> {
        let report = match self.save_report(admission, &settled).await {
            Ok(report) => report,
            Err(error) => {
                // Children have drained, but there is no durable report.
                // The task table may still be writable. Keep the original
                // failure and leave command recovery to the controller.
                let failed = TaskConclusion::failed(None, TaskTerminalReason::RESULT_NOT_SAVED);
                if self.finish_task(admission.task, failed).await.is_err() {
                    tracing::warn!(
                        task_run_id = %admission.task,
                        "could not record the failed server task"
                    );
                }
                return Err(error);
            }
        };
        let outcome = self.settle_task(admission, &settled, &report).await?;
        self.finish_commands(settled.delivered, settled.pending)
            .await?;
        self.publish_completion(report, settled.exhaustion, outcome)
            .await
    }

    async fn persist_report(&self, settled: &SettledTurn, report: &CompletionReport) -> Result<()> {
        if report.status == CompletionStatus::Failed
            && let Err(error) = &settled.result
        {
            tracing::warn!(error = %crate::redact::redact(&format!("{error:#}")), "server execution failed");
            self.sink
                .error(crate::protocol::diagnostics::EXECUTION_FAILED_MESSAGE);
        }
        let mut transcript = self.sink.transcript();
        transcript.push(crate::protocol::TranscriptItem::CompletionReport(Box::new(
            report.clone(),
        )));
        crate::runtime::session::persist(
            self.storage,
            self.id,
            &self.core.agent,
            &self.core.todo_store,
            &self.core.plan_store,
            &transcript,
        )
        .await
    }

    async fn finish_task(&self, task: TaskRunId, conclusion: TaskConclusion) -> Result<()> {
        self.core
            .run_session
            .complete(
                task,
                Some(self.core.agent.take_timing_checkpoint()),
                conclusion,
            )
            .await?;
        Ok(())
    }

    async fn settle_task(
        &self,
        admission: &TurnAdmission,
        settled: &SettledTurn,
        report: &CompletionReport,
    ) -> Result<TaskOutcome> {
        let storage = self.storage;
        let id = self.id;
        let status = report.status;
        let result = &settled.result;
        let exhaustion = settled.exhaustion;
        let outcome = match status {
            crate::completion_report::CompletionStatus::Completed => TaskOutcome::Succeeded,
            crate::completion_report::CompletionStatus::Interrupted => TaskOutcome::Cancelled,
            crate::completion_report::CompletionStatus::Blocked
            | crate::completion_report::CompletionStatus::BudgetExhausted => TaskOutcome::Blocked,
            _ => TaskOutcome::Failed,
        };
        let reason = outcome.requires_reason().then(|| {
            TaskTerminalReason::new(
                if exhaustion.is_some() {
                    TaskTerminalReasonCode::BudgetExhausted
                } else if outcome == TaskOutcome::Cancelled {
                    TaskTerminalReasonCode::UserCancelled
                } else {
                    TaskTerminalReasonCode::ExecutionFailure
                },
                result
                    .as_ref()
                    .err()
                    .map(|e| e.to_string())
                    .as_deref()
                    .unwrap_or("Task did not satisfy its completion contract"),
            )
        });
        self.finish_task(admission.task, TaskConclusion { outcome, reason })
            .await?;
        storage
            .mark_session_termination(id, report.status.session_status(), exhaustion)
            .await?;
        Ok(outcome)
    }

    async fn finish_commands(&self, delivered: Vec<String>, pending: Vec<String>) -> Result<()> {
        self.storage
            .finish_server_commands(self.id, self.turn.run, &delivered)
            .await?;
        for request_id in pending {
            self.sink
                .publish_followup_interruption(self.turn.run, &request_id);
        }
        self.sink.forget_followups(self.turn.run);
        Ok(())
    }

    async fn publish_completion(
        &self,
        report: CompletionReport,
        exhaustion: Option<RunBudgetExhaustion>,
        outcome: TaskOutcome,
    ) -> Result<CompletionStatus> {
        self.storage
            .api_audit(
                None,
                Some(self.id.as_i64()),
                Some(self.turn.run),
                self.turn.run,
                "completion",
                match outcome {
                    TaskOutcome::Succeeded => "succeeded",
                    TaskOutcome::Cancelled => "cancelled",
                    TaskOutcome::Blocked => "blocked",
                    _ => "failed",
                },
            )
            .await?;
        crate::server::artifacts::Artifacts::new(self.storage.home_dir())?
            .publish_completion(self.storage, self.id.as_i64(), self.turn.run, &report)
            .await?;
        if let Some(goal) = self.turn.goal {
            self.core
                .agent
                .goal
                .finish_from_report(goal, &report, exhaustion)
                .await?;
        }
        self.sink.completion(&report);
        Ok(report.status)
    }
}

pub(super) fn execution_status(
    result: &Result<AgentRunResult>,
    cancel: &CancellationToken,
    exhaustion: Option<RunBudgetExhaustion>,
) -> CompletionStatus {
    if exhaustion.is_some() {
        crate::completion_report::CompletionStatus::BudgetExhausted
    } else if cancel.is_cancelled() || matches!(&result, Ok(AgentRunResult::Interrupted(_))) {
        crate::completion_report::CompletionStatus::Interrupted
    } else {
        match &result {
            Ok(AgentRunResult::Completed(_)) => {
                crate::completion_report::CompletionStatus::Completed
            }
            Ok(AgentRunResult::Incomplete { failure, .. }) => match failure.outcome {
                crate::agent::CompletionFailureOutcome::Unverified => {
                    crate::completion_report::CompletionStatus::Unverified
                }
                crate::agent::CompletionFailureOutcome::Blocked => {
                    crate::completion_report::CompletionStatus::Blocked
                }
                crate::agent::CompletionFailureOutcome::Failed => {
                    crate::completion_report::CompletionStatus::Failed
                }
                crate::agent::CompletionFailureOutcome::Cancelled => {
                    crate::completion_report::CompletionStatus::Interrupted
                }
            },
            Ok(AgentRunResult::Waiting(_)) => crate::completion_report::CompletionStatus::Blocked,
            _ => crate::completion_report::CompletionStatus::Failed,
        }
    }
}
