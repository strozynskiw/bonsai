use super::*;
use crate::verification::{UNASKED_LIMIT, VerificationCheckStatus, VerificationWorkflow};

/// What the checks after an edit mean for the final answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum QuickChecks {
    /// Nothing ran.
    NotDue,
    /// They passed, or their result says nothing about the change.
    Settled,
    /// The agent looks at a failure before it answers.
    Failed,
}

impl Agent {
    /// Run the project's quick checks after an edit, without asking the user or
    /// the model. They go through the ordinary `bash` tool, so sandboxing,
    /// hooks, cancellation and evidence capture apply.
    ///
    /// # Errors
    /// Fails when a tool result cannot be recorded.
    pub(super) async fn run_quick_checks(
        &mut self,
        sink: &SharedSink,
        cancellation: &CancellationToken,
    ) -> Result<QuickChecks> {
        let Some(workflow) = self.begin_quick_checks().await else {
            return Ok(QuickChecks::NotDue);
        };
        let started = std::time::Instant::now();
        for (index, check) in workflow.checks.iter().enumerate() {
            let left = UNASKED_LIMIT.saturating_sub(started.elapsed());
            self.run_quick_check(&check.command, left, sink, cancellation)
                .await?;
            if cancellation.is_cancelled() || self.active_run_is_settled() {
                break;
            }
            match self.active_check_status(index) {
                Some(VerificationCheckStatus::Passed) => {}
                Some(status) if status.is_failure() => {
                    self.push_harness_note(&failure_note(&workflow, index));
                    return Ok(QuickChecks::Failed);
                }
                _ => break,
            }
        }
        Ok(QuickChecks::Settled)
    }

    async fn run_quick_check(
        &mut self,
        command: &str,
        limit: std::time::Duration,
        sink: &SharedSink,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let response = StreamedResponse {
            tool_calls: vec![ToolCall {
                id: format!("check_{}", uuid::Uuid::now_v7().simple()),
                name: "bash".to_string(),
                arguments: serde_json::json!({
                    "command": command,
                    "workdir": ".",
                    "timeout": limit.as_secs().max(1),
                })
                .to_string(),
            }],
            ..StreamedResponse::default()
        };
        self.push_model_response_message(
            build_assistant_message(&response)?,
            crate::provider::ResponseId::new(),
        );
        let registry = self.tool_registry.clone();
        self.execute_tool_calls(
            &response.tool_calls,
            &registry,
            ToolDecisions::default(),
            sink,
            cancellation.clone(),
            QueuedMessageState {
                receiver: &mut None,
                pending: &mut VecDeque::new(),
                cancelled_ids: &mut HashSet::new(),
            },
        )
        .await?;
        Ok(())
    }
}

/// Tell the model that its answer has to wait, and what is left to check.
fn failure_note(workflow: &VerificationWorkflow, failed: usize) -> String {
    let command = &workflow.checks[failed].command;
    let rest = workflow.checks[failed + 1..]
        .iter()
        .map(|check| format!("{:?}", check.command))
        .collect::<Vec<_>>()
        .join(", ");
    let rest = if rest.is_empty() {
        String::new()
    } else {
        format!(" Once it passes, run {rest} too.")
    };
    format!(
        "Bonsai ran the project's checks after your edits and {command:?} failed; its output is above. Your answer was held back and not shown. If your change caused this, fix it and rerun that exact command.{rest} If it has another cause, such as a failure from before your change or something this machine lacks, leave it alone. Then give your complete final answer: what changed, what was checked, and what still fails and why."
    )
}
