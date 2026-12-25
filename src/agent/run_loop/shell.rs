//! A shell command the user typed in the composer, without a model turn.
use super::*;

/// The longest a foreground command may run; `bash` caps it at the same value.
const USER_COMMAND_TIMEOUT_SECS: u64 = 900;

/// Names the frame that carries a user command's output to the model.
const USER_COMMAND_SOURCE: &str = "user shell command";

impl Agent {
    /// Run one user command through the active persona's `bash` tool, so its
    /// permissions, sandbox, hooks, output bounds and cancellation apply.
    ///
    /// No model is called. The command and its output join the conversation as
    /// framed untrusted data, which the next turn can read. They are not
    /// recorded as a tool call: the model did not ask for one, and the user's
    /// own changes must not count as the agent's work.
    ///
    /// # Errors
    /// Fails when the active persona has no `bash` tool.
    pub(crate) async fn run_user_command(
        &mut self,
        command: &str,
        cancellation: CancellationToken,
        sink: SharedSink,
    ) -> Result<crate::output::ToolExecutionStatus> {
        let registry = self.tool_registry.clone();
        anyhow::ensure!(
            registry.get("bash").is_some(),
            "The {} agent cannot run shell commands. Switch agent with Shift+Tab.",
            self.persona_label()
        );
        self.refresh_execution_policy_snapshot();
        let call = ToolCall {
            id: format!("{USER_COMMAND_ID_PREFIX}{}", uuid::Uuid::now_v7().simple()),
            name: "bash".to_string(),
            // No `workdir`: the command shares the agent's shell directory.
            arguments: serde_json::json!({
                "command": command,
                "timeout": USER_COMMAND_TIMEOUT_SECS,
            })
            .to_string(),
        };
        self.wait_for_detached_readers(&call, &registry, &cancellation, &sink)
            .await;
        let command_scope = tokio::select! {
            biased;
            _ = cancellation.cancelled() => None,
            baseline = CommandBaseline::capture(
                &self.project_root,
                self.workspace_capture(),
                &self.verification.file_texts,
            ) => baseline.map(|baseline| (Arc::new(baseline), self.project_root.clone())),
        };
        // If the wait was cancelled, the batch reports the call as interrupted.
        let results = self
            .run_tool_batch(
                vec![call],
                &ToolCallEnv {
                    mutation_scope: None,
                    command_scope,
                    background_wakes: self.background_wakes.clone(),
                    tool_registry: registry,
                    tool_decisions: &ToolDecisions::default(),
                    sink: sink.clone(),
                    cancellation_token: cancellation,
                    hooks: self.hooks.clone(),
                    tool_origin: self.tool_origin.clone(),
                    max_tool_duration: self.budget.max_tool_duration,
                    child_budget: crate::run_budget::ChildBudget::default(),
                    delegation_cancellation: None,
                    timing: self.timing.clone(),
                },
                &mut false,
                &mut QueuedMessageState {
                    receiver: &mut None,
                    pending: &mut VecDeque::new(),
                    cancelled_ids: &mut HashSet::new(),
                },
                None,
            )
            .boxed()
            .await;
        let Some(result) = results.into_iter().next() else {
            return Ok(crate::output::ToolExecutionStatus::Interrupted);
        };
        self.push_untrusted_runtime_note(
            MessageProvenance::UntrustedData,
            USER_COMMAND_SOURCE,
            &format!(
                "The user ran this shell command from the composer.\n$ {command}\nResult: {}\n\n{}",
                result.status.label(),
                result.output.rendered_summary()
            ),
        );
        self.emit_context_updated(&sink);
        Ok(result.status)
    }

    /// Hold a command that may write until detached agents finish reading the
    /// checkout, as a model-requested batch does.
    async fn wait_for_detached_readers(
        &self,
        call: &ToolCall,
        registry: &ToolRegistry,
        cancellation: &CancellationToken,
        sink: &SharedSink,
    ) {
        let Some(runner) = &self.subagent_runner else {
            return;
        };
        if !runner.subagents().has_active_detached()
            || !(conflicts_with_detached_read(call, registry, &self.project_root)
                || registry
                    .get(&call.name)
                    .is_some_and(|tool| self.hooks.tool_may_rewrite(tool.hook_match_name())))
        {
            return;
        }
        sink.thinking("Waiting for background agents to finish reading");
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {}
            _ = runner.subagents().wait_for_detached_readers() => {}
        }
    }
}
