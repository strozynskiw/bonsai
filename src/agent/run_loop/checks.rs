//! A check run the user asked for: the project's own commands, without a model.
use super::*;
use crate::verification::{
    VerificationCheckRecord, VerificationCheckStatus, VerificationKind, VerificationWorkflow,
};

/// The longest a foreground command may run; `bash` caps it at the same value.
const CHECK_TIMEOUT_SECS: u64 = 900;

impl Agent {
    /// Run every check of `workflow` once through the ordinary `bash` tool, so
    /// permissions, sandboxing, hooks, cancellation and evidence capture apply.
    /// Nothing is repaired: a failure is reported and the next check still runs.
    ///
    /// The conversation is kept, and receives the commands and their output so
    /// a later "fix this" starts from the evidence.
    ///
    /// # Errors
    /// Fails outside the coding agent, or when a tool result cannot be recorded.
    pub(crate) async fn run_checks(
        &mut self,
        input: UserInput,
        workflow: &VerificationWorkflow,
        cancellation: CancellationToken,
        sink: SharedSink,
    ) -> Result<AgentRunResult> {
        anyhow::ensure!(
            self.mode == AgentMode::Coding,
            "Checks require the coding agent"
        );
        #[cfg(unix)]
        self.checkpoint_before_prompt(&input, &sink).await;
        self.begin_verification_observation_window();
        self.refresh_execution_policy_snapshot();
        self.begin_completion_task(TaskCompletionContract::verification_action());
        // The text names configured commands. It is not a prompt to expand
        // mentions in: `npm test @scope/package` attaches no file.
        self.push_user_message_raw(&input.text);
        self.observe_user_turn_for_episodes(&input.text);
        self.last_retryable_turn = false;
        self.arm_check_report(workflow.kind, &workflow.checks);

        #[cfg(unix)]
        let journal = self.rewind_journal();
        let run = self.execute_checks(workflow, cancellation, &sink);
        #[cfg(unix)]
        let result = match journal {
            Some(journal) => journal.scope(run).await,
            None => run.await,
        };
        #[cfg(not(unix))]
        let result = run.await;
        #[cfg(unix)]
        self.persist_turn_checkpoint(&sink).await;
        self.finish_verification_run(&result).await;
        if result.is_ok() {
            self.emit_context_updated(&sink);
        }
        result
    }

    async fn execute_checks(
        &mut self,
        workflow: &VerificationWorkflow,
        cancellation: CancellationToken,
        sink: &SharedSink,
    ) -> Result<AgentRunResult> {
        let response = StreamedResponse {
            tool_calls: workflow
                .checks
                .iter()
                .map(|check| ToolCall {
                    id: format!("check_{}", uuid::Uuid::now_v7().simple()),
                    name: "bash".to_string(),
                    arguments: serde_json::json!({
                        "command": check.command,
                        "workdir": ".",
                        "timeout": CHECK_TIMEOUT_SECS,
                    })
                    .to_string(),
                })
                .collect(),
            ..StreamedResponse::default()
        };
        self.push_model_response_message(
            build_assistant_message(&response)?,
            crate::provider::ResponseId::new(),
        );
        let registry = self.tool_registry.clone();
        let outcome = self
            .execute_tool_calls(
                &response.tool_calls,
                &registry,
                ToolDecisions::default(),
                sink,
                cancellation,
                QueuedMessageState {
                    receiver: &mut None,
                    pending: &mut VecDeque::new(),
                    cancelled_ids: &mut HashSet::new(),
                },
            )
            .await?;
        let checks = self
            .verification_runs()
            .last()
            .map(|run| run.checks.as_slice())
            .unwrap_or_default();
        let text = check_summary(workflow.kind, checks, outcome.interrupted_mid_tools);
        // Close the tool exchange: the next request may go to a provider that
        // rejects a conversation ending in tool results.
        self.push_message(
            ChatCompletionRequestAssistantMessageArgs::default()
                .content(text.as_str())
                .build()?
                .into(),
        );
        sink.assistant_delta(&text);
        sink.assistant_done();
        Ok(if outcome.interrupted_mid_tools {
            AgentRunResult::Interrupted(text)
        } else {
            self.note_completion_answered();
            AgentRunResult::Completed(text)
        })
    }
}

fn check_summary(
    kind: VerificationKind,
    checks: &[VerificationCheckRecord],
    interrupted: bool,
) -> String {
    let subject = match kind {
        VerificationKind::Test => "Tests",
        VerificationKind::Build => "Build",
    };
    let result = if interrupted {
        "stopped"
    } else if checks.iter().any(|check| check.status.is_failure()) {
        "failed"
    } else if !checks.is_empty()
        && checks
            .iter()
            .all(|check| check.status == VerificationCheckStatus::Passed)
    {
        // A successful run already has a command-by-command report.
        // Keep the detail here when something still needs attention.
        return format!("{subject} passed.");
    } else {
        "did not finish"
    };
    let lines = checks
        .iter()
        .map(|check| {
            let result = match (check.status, check.exit_code) {
                (VerificationCheckStatus::Passed, _) => "passed".to_string(),
                (VerificationCheckStatus::Failed, Some(code)) => {
                    format!("failed, exit code {code}")
                }
                (VerificationCheckStatus::Failed, None) => "failed".to_string(),
                (VerificationCheckStatus::TimedOut, _) => {
                    format!("stopped after {} minutes", CHECK_TIMEOUT_SECS / 60)
                }
                (VerificationCheckStatus::Pending, Some(code)) => {
                    format!("unconfirmed, exit code {code}")
                }
                (VerificationCheckStatus::Pending, None) => "did not run".to_string(),
            };
            let command = &check.command;
            if command.contains(['`', '\n', '\r']) {
                // A shell substitution must not close its own code span.
                let fence = crate::util::format::markdown_fence(command);
                format!("- {result}\n{fence}sh\n{command}\n{fence}")
            } else {
                format!("- `{command}`: {result}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{subject} {result}.\n\n{lines}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verification::{VerificationCheck, VerificationRunRecord};

    #[test]
    fn successful_check_summary_leaves_commands_in_the_report() {
        for (kind, expected) in [
            (VerificationKind::Test, "Tests passed."),
            (VerificationKind::Build, "Build passed."),
        ] {
            let mut run = VerificationRunRecord::running(
                kind,
                &[VerificationCheck {
                    name: "suite".into(),
                    command: "make check".into(),
                }],
            );
            run.checks[0].record_attempt("ok", VerificationCheckStatus::Passed, Some(0), 1);
            assert_eq!(check_summary(kind, &run.checks, false), expected);
            assert!(check_summary(kind, &run.checks, true).contains("stopped"));
            assert!(check_summary(kind, &[], false).contains("did not finish"));
        }
    }

    #[test]
    fn failed_check_summary_keeps_shell_backticks_inside_code() {
        let kind = VerificationKind::Test;
        for command in [
            "echo `date`",
            "printf 'a\n```\nb'",
            "make check\n# [test](file)",
        ] {
            let mut run = VerificationRunRecord::running(
                kind,
                &[VerificationCheck {
                    name: "suite".into(),
                    command: command.into(),
                }],
            );
            run.checks[0].record_attempt("bad", VerificationCheckStatus::Failed, Some(2), 1);
            let text = check_summary(kind, &run.checks, false);
            let fence = if command.contains("```") {
                "````"
            } else {
                "```"
            };
            assert!(
                text.contains(&format!("{fence}sh\n{command}\n{fence}")),
                "{text}"
            );
            assert!(text.contains("failed, exit code 2"), "{text}");
        }
    }

    #[test]
    fn report_detail_distinguishes_unconfirmed_results_from_unrun_checks() {
        let kind = VerificationKind::Test;
        let mut run = VerificationRunRecord::running(
            kind,
            &[VerificationCheck {
                name: "suite".into(),
                command: "node --test".into(),
            }],
        );
        assert!(check_summary(kind, &run.checks, false).contains("did not run"));
        for code in [0, 1] {
            run.checks[0].record_attempt("test", VerificationCheckStatus::Pending, Some(code), 1);
            let summary = check_summary(kind, &run.checks, false);
            assert!(
                summary.contains(&format!("unconfirmed, exit code {code}")),
                "{summary}"
            );
        }
    }
}
