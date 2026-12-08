use super::*;
use crate::output::ToolExecutionStatus;
use crate::verification::{
    VerificationBinding, VerificationCheck, VerificationCheckRecord, VerificationCheckStatus,
    VerificationKind, VerificationProfile, VerificationReasoningEscalation, VerificationRunRecord,
    VerificationRunStatus, VerificationTerminalReason, VerificationWorkflow, VerifyAfterEdit,
    normalize_verification_command,
};

const MAX_VERIFICATION_REPAIR_ATTEMPTS: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
enum VerificationRecoveryEvent {
    Repair {
        command: String,
        signature: String,
        attempt: u32,
        reasoning_escalation: Option<VerificationReasoningEscalation>,
    },
    FlakyRerun {
        command: String,
        signature: String,
    },
    UnstablePass {
        command: String,
    },
}

impl VerificationRecoveryEvent {
    fn harness_note(&self) -> String {
        match self {
            Self::Repair {
                command,
                signature,
                attempt,
                reasoning_escalation,
            } => {
                let escalation = reasoning_escalation
                    .as_ref()
                    .map_or_else(String::new, |event| {
                        format!(
                            "\n- Request-local reasoning: {} -> {} (saved model setting unchanged)",
                            event.from, event.to
                        )
                    });
                format!(
                    "Typed verification recovery event: recoverable_failure\n\
                 - Command: {command}\n\
                 - Failure signature: {signature}\n\
                 - Repair attempt: {attempt}/{MAX_VERIFICATION_REPAIR_ATTEMPTS}{escalation}\n\
                 Make one focused repair using the diagnostic in the preceding tool result, then rerun the exact configured command. Do not broaden the task or repeat unchanged inspections."
                )
            }
            Self::FlakyRerun { command, signature } => format!(
                "Typed verification recovery event: suspected_flaky\n\
                 - Command: {command}\n\
                 - Changed failure signature: {signature}\n\
                 The workspace did not change between failures. Rerun this exact command once without editing. A pass will be recorded as unstable; another failure will stop the run."
            ),
            Self::UnstablePass { command } => format!(
                "Typed verification recovery event: unstable_pass\n\
                 - Command: {command}\n\
                 The check passed on a no-change rerun after failing. Report it as unstable, continue only with remaining configured checks, and do not claim stable verification."
            ),
        }
    }
}

impl Agent {
    pub(super) async fn verification_workspace_binding(
        &self,
        command_cwd: &Path,
        command: &str,
    ) -> VerificationBinding {
        if self.workspace_trust == crate::workspace_trust::WorkspaceTrust::Restricted {
            // Git-based identity capture may invoke repository clean filters.
            // Without a safe binding, verification must remain unconfirmed.
            return VerificationBinding::Blocked {
                reason: VerificationTerminalReason::EnvironmentBlocked,
            };
        }
        capture_verification_workspace_binding(&self.project_root, command_cwd, command).await
    }

    pub(super) fn verification_is_active(&self) -> bool {
        self.verification.active_verification.is_some()
    }

    pub(super) fn verification_reasoning_for_request(&self) -> Option<ReasoningSelection> {
        let active = self.verification.active_verification.as_ref()?;
        active.reasoning_override.or_else(|| {
            if active.last_failure_signature.is_some() {
                None
            } else {
                self.provider.reasoning().lower_for_mechanical_turn()
            }
        })
    }

    pub(super) fn begin_verification_observation_window(&mut self) {
        self.verification.observed_verification_run_indices.clear();
    }

    /// Remember only direct human requests; this is evidence classification,
    /// never permission to execute a command.
    pub(super) fn begin_requested_shell_checks(&mut self, prompt: &str, goal_id: Option<&str>) {
        let previous_goal = self.verification.requested_check_goal_id.as_deref();
        let same_goal = goal_id.is_some() && previous_goal == goal_id;
        if previous_goal != goal_id
            || (!same_goal
                && !crate::task_intent::TaskPromptKind::classify(prompt).is_continuation())
        {
            self.verification.requested_shell_checks.clear();
            self.verification.requested_cargo_checks.clear();
        }
        self.verification.requested_check_goal_id = goal_id.map(str::to_owned);
        self.add_requested_shell_checks(prompt);
    }

    pub(super) fn add_requested_shell_checks(&mut self, prompt: &str) {
        let lower = prompt.to_ascii_lowercase();
        if super::completion::supersedes_goal(prompt)
            || [
                "not run",
                "don't run",
                "never run",
                "no commands",
                "without running",
                "stop that",
                "instead",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase))
        {
            self.verification.requested_shell_checks.clear();
            self.verification.requested_cargo_checks.clear();
        }
        self.verification
            .requested_shell_checks
            .extend(requested_shell_checks(prompt));
        self.verification
            .requested_cargo_checks
            .extend(requested_cargo_checks(prompt));
        let (scripts, cargo) = coordinated_requested_checks(prompt);
        self.verification.requested_shell_checks.extend(scripts);
        self.verification.requested_cargo_checks.extend(cargo);
    }

    pub(super) fn verification_kind_for_call(
        &self,
        command: &str,
        arguments: &str,
    ) -> Option<VerificationKind> {
        self.verification_kind_for_command(command)
            .or_else(|| {
                self.is_requested_shell_check(command, arguments)
                    .then_some(VerificationKind::Test)
            })
            .or_else(|| {
                (self
                    .verification
                    .requested_cargo_checks
                    .contains("test--no-run")
                    && command_has_cargo_check(command, "test--no-run")
                    && matches!(
                        (
                            bash_command_cwd(&self.project_root, arguments).canonicalize(),
                            self.project_root.canonicalize()
                        ),
                        (Ok(cwd), Ok(root)) if cwd == root
                    ))
                .then_some(VerificationKind::Build)
            })
    }

    fn is_requested_shell_check(&self, command: &str, arguments: &str) -> bool {
        let Ok(root) = self.project_root.canonicalize() else {
            return false;
        };
        let Ok(cwd) = bash_command_cwd(&self.project_root, arguments).canonicalize() else {
            return false;
        };
        cwd == root
            && self
                .verification
                .requested_shell_checks
                .iter()
                .any(|check| {
                    command_has_shell_check(command, check)
                        && root
                            .join(&check.1)
                            .canonicalize()
                            .is_ok_and(|script| script.starts_with(&root) && script.is_file())
                })
    }

    pub(super) async fn capture_pending_verification_bindings(
        &mut self,
        calls: &[ToolCall],
    ) -> HashMap<String, String> {
        let mut suppressed = HashMap::new();
        for call in calls {
            if call.name != "bash" {
                continue;
            }
            let Some(command) = bash_command(&call.arguments) else {
                continue;
            };
            if self
                .verification_kind_for_call(&command, &call.arguments)
                .is_none()
            {
                continue;
            }
            let fallback_cwd = bash_command_cwd(&self.project_root, &call.arguments);
            let command_cwd = match serde_json::from_str(&call.arguments) {
                Ok(arguments) => match self.tool_registry.get("bash") {
                    Some(tool) => tool.execution_cwd(&arguments).await.unwrap_or(fallback_cwd),
                    None => fallback_cwd,
                },
                Err(_) => fallback_cwd,
            };
            let binding = self
                .verification_workspace_binding(&command_cwd, &command)
                .await;
            self.verification
                .pending_verification_bindings
                .insert(call.id.clone(), binding.clone());
            if self.has_deterministic_failure(&command, &binding) {
                self.verification
                    .suppressed_verification_calls
                    .insert(call.id.clone());
                suppressed.insert(
                    call.id.clone(),
                    format!(
                        "Verification blocked: {command:?} already produced the same deterministic failure for unchanged inputs."
                    ),
                );
            }
        }
        suppressed
    }

    /// Reset to a focused coding context and arm typed verification evidence.
    pub(crate) async fn begin_verification_run(
        &mut self,
        kind: VerificationKind,
        checks: &[VerificationCheck],
        prompt: &str,
    ) {
        self.begin_verification_observation_window();
        self.begin_focused_coding_run(prompt, TaskCompletionContract::verification_action())
            .await;
        self.arm_verification_record(kind, checks);
    }

    fn arm_verification_record(&mut self, kind: VerificationKind, checks: &[VerificationCheck]) {
        if let Some(active) = self.verification.active_verification.take()
            && let Some(record) = self
                .verification
                .verification_runs
                .get_mut(active.record_index)
        {
            record.status = VerificationRunStatus::Interrupted;
            record.finished_at_ms = Some(crate::util::time::now_ms());
        }
        let record_index = self.verification.verification_runs.len();
        self.verification
            .verification_runs
            .push(VerificationRunRecord::running(kind, checks));
        self.verification.active_verification = Some(ActiveVerificationRun {
            record_index,
            last_check_snapshot: None,
            last_failure_signature: None,
            flaky_rerun_used: false,
            unstable_observed: false,
            reasoning_override: None,
            pending_blocker: None,
        });
    }

    pub(super) fn reset_after_edit_verification(&mut self) {
        self.verification.after_edit_verification_pending = false;
        self.verification.after_edit_verification_injected = false;
    }

    pub(super) fn note_typed_verification_worthy_mutation(&mut self, paths: Vec<String>) {
        let relevant = self.verification_relevant_mutation_paths(&paths);
        if paths.is_empty() || !relevant.is_empty() {
            self.mark_latest_verification_stale(&relevant);
            self.note_completion_verification_relevant_mutation();
            self.verification.after_edit_verification_pending = true;
        }
        self.self_review.note_typed_mutation(paths);
        self.note_completion_workspace_mutation();
    }

    pub(super) fn note_bash_window_verification_worthy_mutation(&mut self, paths: Vec<String>) {
        let relevant = self.verification_relevant_mutation_paths(&paths);
        if paths.is_empty() || !relevant.is_empty() {
            self.mark_latest_verification_stale(&relevant);
            self.note_completion_verification_relevant_mutation();
            self.verification.after_edit_verification_pending = true;
        }
        self.self_review.note_bash_window_mutation(paths);
        self.note_completion_workspace_mutation();
    }

    /// The subset of mutated paths a configured or observed check can observe,
    /// expressed project-relative so both relevance checks agree on it. Source
    /// and known build inputs count even before a check command is available.
    fn verification_relevant_mutation_paths(&self, paths: &[String]) -> Vec<String> {
        let commands = self.verification_input_commands();
        paths
            .iter()
            .map(|path| self.project_relative_path(path))
            .filter(|path| {
                if commands.is_empty() {
                    crate::agent::is_potential_verification_input(path)
                } else {
                    commands.iter().any(|command| {
                        crate::agent::run_loop_executor::is_relevant_verification_input(
                            path, command,
                        )
                    })
                }
            })
            .collect()
    }

    /// A tool-reported path in the form the digest scope and the relevance
    /// predicate both use.
    fn project_relative_path(&self, path: &str) -> String {
        let path = std::path::Path::new(path);
        let relative = path.strip_prefix(&self.project_root).unwrap_or(path);
        relative.to_string_lossy().replace('\\', "/")
    }

    /// Every command whose inputs define verification relevance here: the ones
    /// already observed plus the resolved profile, so a configured check that
    /// has not run yet still contributes its inputs.
    fn verification_input_commands(&self) -> Vec<String> {
        let mut commands = self
            .verification
            .verification_runs
            .iter()
            .rev()
            .find(|run| !run.checks.is_empty())
            .map(|run| {
                run.checks
                    .iter()
                    .map(|check| check.command.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let profile = VerificationProfile::resolve(&self.project_root, &self.config.verification);
        commands.extend(
            profile
                .tests
                .iter()
                .chain(profile.builds.iter())
                .map(|check| check.command.clone()),
        );
        commands.sort_unstable();
        commands.dedup();
        commands
    }

    pub(super) fn mark_latest_verification_stale(&mut self, paths: &[String]) {
        if let Some(record_index) = self
            .verification
            .active_verification
            .as_ref()
            .map(|active| active.record_index)
        {
            let invalidated = self
                .verification
                .verification_runs
                .get_mut(record_index)
                .map(|record| {
                    let mut invalidated = Vec::new();
                    for check in &mut record.checks {
                        if check.status == VerificationCheckStatus::Passed {
                            check.status = VerificationCheckStatus::Pending;
                            check.delivered_binding = None;
                            invalidated.push(check.name.clone());
                        }
                    }
                    invalidated
                })
                .unwrap_or_default();
            if !invalidated.is_empty() {
                self.push_harness_note(&format!(
                    "The active verification gate was invalidated by a workspace mutation. After the focused repair succeeds, rerun these previously passing checks against the final workspace: {}.",
                    invalidated.join(", ")
                ));
            }
            return;
        }
        let mut invalidated = false;
        for record in &mut self.verification.verification_runs {
            if !matches!(
                record.status,
                VerificationRunStatus::Passed | VerificationRunStatus::Unstable
            ) {
                continue;
            }
            invalidated = true;
            record.status = VerificationRunStatus::Stale;
            record.observed_final_workspace = Some(false);
            for path in paths {
                if !record.workspace_changes_after_last_check.contains(path) {
                    record.workspace_changes_after_last_check.push(path.clone());
                }
            }
        }
        if invalidated {
            self.verification.after_edit_verification_injected = false;
        }
    }

    /// Inject one configured post-edit verification workflow before completion.
    /// Returns `true` when the run loop should continue for the verification turn.
    pub(super) async fn maybe_verify_after_edit(
        &mut self,
        sink: &SharedSink,
        cancellation_token: CancellationToken,
    ) -> bool {
        if !self.verification.after_edit_verification_pending
            || self.verification.after_edit_verification_injected
            || self.verification.active_verification.is_some()
            || self.mode != AgentMode::Coding
        {
            return false;
        }
        self.verification.after_edit_verification_pending = false;
        self.verification.after_edit_verification_injected = true;
        let policy = self.config.verification.after_edit;
        let stale_kind = self
            .verification
            .verification_runs
            .last()
            .filter(|run| run.status == VerificationRunStatus::Stale)
            .map(|run| run.kind);
        if policy == VerifyAfterEdit::Off && stale_kind.is_none() {
            if self.current_completion_verification_runs().is_empty() {
                self.record_skipped_profile(
                    VerificationKind::Test,
                    &[],
                    VerificationTerminalReason::PolicyDisabled,
                );
            }
            return false;
        }

        let profile = VerificationProfile::resolve(&self.project_root, &self.config.verification);
        let kind = if let Some(kind) = stale_kind {
            kind
        } else if !profile.tests.is_empty() {
            VerificationKind::Test
        } else if !profile.builds.is_empty() {
            VerificationKind::Build
        } else {
            sink.status("Post-edit verification skipped: no checks are configured or detected.");
            self.record_skipped_profile(
                VerificationKind::Test,
                &[],
                VerificationTerminalReason::Irrelevant,
            );
            return false;
        };
        let workflow = VerificationWorkflow {
            kind,
            checks: profile.checks(kind).to_vec(),
            prompt: match profile.workflow_prompt(kind) {
                Ok(prompt) => prompt,
                Err(message) => {
                    sink.status(&format!("Post-edit verification skipped: {message}"));
                    self.record_skipped_profile(
                        kind,
                        profile.checks(kind),
                        VerificationTerminalReason::EnvironmentBlocked,
                    );
                    return false;
                }
            },
        };

        if policy == VerifyAfterEdit::Ask
            && stale_kind.is_none()
            && let Err(reason) = self
                .confirm_after_edit_verification(kind, cancellation_token)
                .await
        {
            self.record_skipped_profile(kind, &workflow.checks, reason);
            return false;
        }

        let label = if stale_kind.is_some() {
            "Stale verification repair"
        } else {
            "Post-edit verification"
        };
        sink.transient_status(&format!(
            "{label}: running the configured {} profile…",
            kind.label()
        ));
        self.arm_verification_record(kind, &workflow.checks);
        self.push_harness_note(&format!(
            "Post-edit verification gate. The coding work is complete; now execute this bounded verification-only workflow before finishing.\n\n{}",
            workflow.prompt
        ));
        true
    }

    async fn confirm_after_edit_verification(
        &self,
        kind: VerificationKind,
        cancellation_token: CancellationToken,
    ) -> Result<(), VerificationTerminalReason> {
        let Some(interaction) = self.interaction.as_ref() else {
            return Err(VerificationTerminalReason::EnvironmentBlocked);
        };
        let outcome = interaction
            .request_with_cancellation(
                |request_id| InteractionRequest::Question {
                    request_id,
                    prompt: format!(
                        "Run the configured {} profile before finishing?",
                        kind.label()
                    ),
                    header: Some("Verify changes".to_string()),
                    options: vec![
                        QuestionOption {
                            label: "Verify".to_string(),
                            description: "Run the configured checks now".to_string(),
                            preselected: false,
                        },
                        QuestionOption {
                            label: "Finish".to_string(),
                            description: "Skip verification for this turn".to_string(),
                            preselected: false,
                        },
                    ],
                    multiple: false,
                    origin: None,
                },
                cancellation_token,
            )
            .await;
        match outcome {
            Ok(InteractionOutcome::Question(Some(InteractionAnswer::Choices(choices))))
                if choices.first() == Some(&0) =>
            {
                Ok(())
            }
            Ok(InteractionOutcome::Question(Some(_))) => {
                Err(VerificationTerminalReason::UserSkipped)
            }
            Ok(_) => Err(VerificationTerminalReason::UserSkipped),
            Err(crate::interaction::InteractionStatus::Noninteractive) => {
                Err(VerificationTerminalReason::EnvironmentBlocked)
            }
            Err(crate::interaction::InteractionStatus::Cancelled) => {
                Err(VerificationTerminalReason::Cancelled)
            }
        }
    }

    pub(crate) fn verification_runs(&self) -> &[VerificationRunRecord] {
        &self.verification.verification_runs
    }

    pub(super) fn verification_kind_for_command(&self, command: &str) -> Option<VerificationKind> {
        let normalized = normalize_verification_command(command);
        let active_kind = self
            .verification
            .active_verification
            .as_ref()
            .and_then(|active| self.verification.verification_runs.get(active.record_index))
            .and_then(|run| {
                run.checks
                    .iter()
                    .any(|check| normalize_verification_command(&check.command) == normalized)
                    .then_some(run.kind)
            });
        active_kind
            .or_else(|| {
                self.config
                    .verification
                    .test
                    .as_deref()
                    .is_some_and(|checks| {
                        checks
                            .iter()
                            .any(|check| normalize_verification_command(check) == normalized)
                    })
                    .then_some(VerificationKind::Test)
            })
            .or_else(|| {
                self.config
                    .verification
                    .build
                    .as_deref()
                    .is_some_and(|checks| {
                        checks
                            .iter()
                            .any(|check| normalize_verification_command(check) == normalized)
                    })
                    .then_some(VerificationKind::Build)
            })
            .or_else(|| observed_verification_kind(command))
            .or_else(|| {
                self.tool_registry
                    .get("bash")?
                    .verification_command_rewrite(command)
                    .and_then(|rewritten| observed_verification_kind(&rewritten))
            })
    }

    fn has_deterministic_failure(&self, command: &str, binding: &VerificationBinding) -> bool {
        if !matches!(binding, VerificationBinding::Bound { .. }) {
            return false;
        }
        let normalized = normalize_verification_command(command);
        self.verification.verification_runs.iter().any(|run| {
            run.checks.iter().any(|check| {
                normalize_verification_command(&check.command) == normalized
                    && check.binding.as_ref() == Some(binding)
                    && check.terminal_reason_kind
                        == Some(VerificationTerminalReason::RepeatedDeterministicFailure)
            })
        })
    }

    /// Rebind completion-relevant checks to the workspace about to be delivered.
    pub(crate) async fn revalidate_verification_for_delivery(&mut self, baseline: usize) {
        let run_indices = self
            .verification
            .verification_runs
            .iter()
            .enumerate()
            .skip(baseline)
            .filter_map(|(index, run)| {
                matches!(
                    run.status,
                    VerificationRunStatus::Passed
                        | VerificationRunStatus::Unstable
                        | VerificationRunStatus::Failed
                        | VerificationRunStatus::Blocked
                )
                .then_some(index)
            })
            .collect::<Vec<_>>();
        for run_index in run_indices {
            let checks = self.verification.verification_runs[run_index]
                .checks
                .iter()
                .map(|check| (check.command.clone(), check.binding.clone()))
                .collect::<Vec<_>>();
            let mut delivered_bindings = Vec::with_capacity(checks.len());
            let mut stale = false;
            let mut blocked_reason = None;
            for (command, recorded_binding) in checks {
                let command_cwd = recorded_binding
                    .as_ref()
                    .and_then(binding_command_cwd)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| self.project_root.clone());
                let current = self
                    .verification_workspace_binding(&command_cwd, &command)
                    .await;
                stale |= !bindings_are_fresh(recorded_binding.as_ref(), &current);
                if let VerificationBinding::Blocked { reason } = &current {
                    blocked_reason.get_or_insert(*reason);
                }
                delivered_bindings.push(current);
            }
            let run = &mut self.verification.verification_runs[run_index];
            let was_successful = matches!(
                run.status,
                VerificationRunStatus::Passed | VerificationRunStatus::Unstable
            );
            for (check, delivered) in run.checks.iter_mut().zip(delivered_bindings) {
                check.delivered_binding = Some(delivered);
            }
            run.delivered_workspace_binding = run
                .checks
                .last()
                .and_then(|check| check.delivered_binding.clone());
            if let Some(reason) = blocked_reason {
                run.status = VerificationRunStatus::Blocked;
                run.observed_final_workspace = None;
                run.terminal_reason_kind = Some(reason);
            } else if stale && was_successful {
                run.status = VerificationRunStatus::Stale;
                run.observed_final_workspace = Some(false);
            } else {
                run.observed_final_workspace = Some(!stale);
            }
        }
    }

    pub(crate) fn restore_verification_runs(&mut self, mut runs: Vec<VerificationRunRecord>) {
        let now = crate::util::time::now_ms();
        for run in &mut runs {
            if run.status == VerificationRunStatus::Running {
                run.status = VerificationRunStatus::Interrupted;
                run.finished_at_ms = Some(now);
                run.terminal_reason_kind = Some(VerificationTerminalReason::Interrupted);
                for check in &mut run.checks {
                    if check.status == VerificationCheckStatus::Pending {
                        check.completed_at_ms = Some(now);
                        check.terminal_reason_kind = Some(VerificationTerminalReason::Interrupted);
                    }
                }
            }
        }
        self.verification = VerificationState {
            verification_runs: runs,
            ..VerificationState::default()
        };
    }

    pub(super) async fn record_background_verification_results(
        &mut self,
        tasks: &[crate::background::BackgroundTaskSnapshot],
    ) {
        for task in tasks {
            let Some(capture) = self
                .verification
                .background_verification_bindings
                .remove(&task.id)
            else {
                continue;
            };
            let tool_call_id = task
                .tool_call_id
                .clone()
                .unwrap_or_else(|| format!("background:{}", task.id));
            let arguments = serde_json::json!({
                "command": capture.command.clone(),
                "workdir": task.cwd,
            })
            .to_string();
            let tool_call = ToolCall {
                id: tool_call_id.clone(),
                name: "bash".to_string(),
                arguments,
            };
            let result = ToolOutput::Command {
                rendered: task.completion_report(),
                stdout: task.tail.clone(),
                stderr: String::new(),
                exit_code: task.exit_code,
                timed_out: task.timed_out,
                truncation: None,
            };
            let status = match task.status {
                crate::background::BackgroundTaskStatus::Succeeded => {
                    ToolExecutionStatus::Succeeded
                }
                crate::background::BackgroundTaskStatus::Failed
                | crate::background::BackgroundTaskStatus::TimedOut => ToolExecutionStatus::Failed,
                crate::background::BackgroundTaskStatus::Stopped => {
                    ToolExecutionStatus::Interrupted
                }
                crate::background::BackgroundTaskStatus::Running => {
                    self.verification
                        .background_verification_bindings
                        .insert(task.id.clone(), capture);
                    continue;
                }
            };
            self.verification
                .pending_verification_bindings
                .insert(tool_call_id, capture.binding);
            let active_record_index = self
                .verification
                .active_verification
                .as_ref()
                .map(|active| active.record_index);
            let belongs_to_active =
                capture.record_index.is_some() && capture.record_index == active_record_index;
            if active_record_index.is_none() || belongs_to_active {
                self.record_verification_tool_result(&tool_call, &result, status)
                    .await;
                continue;
            }

            // A detached command may finish during a later, unrelated
            // verification workflow. Record it as its own observed check
            // without letting the shared command text consume that workflow's
            // pending check.
            let unrelated_active = self.verification.active_verification.take();
            self.record_verification_tool_result(&tool_call, &result, status)
                .await;
            self.verification.active_verification = unrelated_active;
        }
    }

    pub(super) async fn record_verification_tool_result(
        &mut self,
        tool_call: &ToolCall,
        result: &ToolOutput,
        status: ToolExecutionStatus,
    ) {
        if tool_call.name != "bash" {
            return;
        }
        let Some(command) = bash_command(&tool_call.arguments) else {
            return;
        };
        if self
            .verification_kind_for_call(&command, &tool_call.arguments)
            .is_none()
        {
            self.verification
                .pending_verification_bindings
                .remove(&tool_call.id);
            self.verification
                .suppressed_verification_calls
                .remove(&tool_call.id);
            return;
        }
        let command_cwd = bash_command_cwd(&self.project_root, &tool_call.arguments);
        let pending_binding = self
            .verification
            .pending_verification_bindings
            .remove(&tool_call.id);
        if status == ToolExecutionStatus::Started {
            let ToolOutput::BackgroundTaskStarted { task_id, .. } = result else {
                return;
            };
            if let Some(task) = self.background_tasks.snapshot(task_id).await {
                let binding = pending_binding
                    .filter(|binding| binding_matches_background_start(binding, &task.cwd))
                    .unwrap_or(VerificationBinding::Blocked {
                        reason: VerificationTerminalReason::EnvironmentBlocked,
                    });
                let record_index = self
                    .verification
                    .active_verification
                    .as_ref()
                    .filter(|active| {
                        self.verification
                            .verification_runs
                            .get(active.record_index)
                            .is_some_and(|record| {
                                let command = normalize_verification_command(&command);
                                record.checks.iter().any(|check| {
                                    normalize_verification_command(&check.command) == command
                                })
                            })
                    })
                    .map(|active| active.record_index);
                if let Some(record_index) = record_index
                    && let Some(check) = self
                        .verification
                        .verification_runs
                        .get_mut(record_index)
                        .and_then(|record| {
                            let command = normalize_verification_command(&command);
                            record.checks.iter_mut().find(|check| {
                                normalize_verification_command(&check.command) == command
                            })
                        })
                {
                    check.tool_call_id = Some(tool_call.id.clone());
                    check.binding = Some(binding.clone());
                }
                self.verification.background_verification_bindings.insert(
                    task_id.clone(),
                    BackgroundVerificationCapture {
                        binding,
                        record_index,
                        command: command.clone(),
                    },
                );
            } else {
                let binding = match pending_binding {
                    Some(binding) => binding,
                    None => {
                        self.verification_workspace_binding(&command_cwd, &command)
                            .await
                    }
                };
                self.record_nonexecuted_verification(
                    &command,
                    Some(&tool_call.id),
                    VerificationTerminalReason::Delegated,
                    binding,
                    "Verification was delegated to an interactive process without a capturable terminal result.",
                );
            }
            return;
        }
        let binding = match pending_binding {
            Some(binding) => binding,
            None if matches!(
                status,
                ToolExecutionStatus::Skipped | ToolExecutionStatus::Interrupted
            ) =>
            {
                VerificationBinding::Blocked {
                    reason: if status == ToolExecutionStatus::Interrupted {
                        VerificationTerminalReason::Interrupted
                    } else {
                        verification_nonexecution_reason(result, status)
                    },
                }
            }
            None => {
                self.verification_workspace_binding(&command_cwd, &command)
                    .await
            }
        };
        if self.verification_kind_for_command(&command).is_none()
            && let Some(cwd) = binding_command_cwd(&binding)
            && self.project_root.canonicalize().ok().as_deref() != Some(Path::new(cwd))
        {
            self.verification
                .suppressed_verification_calls
                .remove(&tool_call.id);
            return;
        }
        let deterministic_failure_suppressed = self
            .verification
            .suppressed_verification_calls
            .remove(&tool_call.id);
        if matches!(
            status,
            ToolExecutionStatus::Skipped | ToolExecutionStatus::Interrupted
        ) {
            let reason = if deterministic_failure_suppressed {
                VerificationTerminalReason::RepeatedDeterministicFailure
            } else if status == ToolExecutionStatus::Interrupted {
                VerificationTerminalReason::Interrupted
            } else {
                verification_nonexecution_reason(result, status)
            };
            let message = if deterministic_failure_suppressed {
                format!(
                    "Verification blocked: {command:?} was not executed because the same workspace already produced a confirmed deterministic failure."
                )
            } else {
                format!(
                    "Verification did not execute {command:?}: {}.",
                    reason.label()
                )
            };
            self.record_nonexecuted_verification(
                &command,
                Some(&tool_call.id),
                reason,
                binding,
                &message,
            );
            return;
        }
        if !matches!(result, ToolOutput::Command { .. }) {
            let reason = verification_nonexecution_reason(result, status);
            let message = format!(
                "Verification did not execute {command:?}: {}.",
                reason.label()
            );
            self.record_nonexecuted_verification(
                &command,
                Some(&tool_call.id),
                reason,
                binding,
                &message,
            );
            return;
        }
        let explicit_requested = self.is_requested_shell_check(&command, &tool_call.arguments)
            && binding_command_cwd(&binding).is_some_and(|cwd| {
                self.project_root.canonicalize().ok().as_deref() == Some(Path::new(cwd))
            });
        let explicit = self
            .verification
            .active_verification
            .as_ref()
            .and_then(|active| self.verification.verification_runs.get(active.record_index))
            .is_some_and(|record| {
                let command = normalize_verification_command(&command);
                record
                    .checks
                    .iter()
                    .any(|check| normalize_verification_command(&check.command) == command)
            })
            || explicit_requested;
        let rewritten_command = self
            .tool_registry
            .get("bash")
            .and_then(|tool| tool.verification_command_rewrite(&command));
        let outcome = verification_check_outcome(
            rewritten_command.as_deref().unwrap_or(&command),
            result,
            status,
        );
        let passed = outcome.0 == VerificationCheckStatus::Passed;
        if explicit_requested
            && passed
            && matches!(&binding, VerificationBinding::Bound { .. })
            && !self.task_requires_explicit_verification()
            && self.verification.requested_shell_checks.len() == 1
            && self.config.verification.after_edit == VerifyAfterEdit::Off
        {
            // The user already supplied the check; don't append a later
            // policy-disabled skip that masks its real result.
            self.verification.after_edit_verification_pending = false;
        }
        self.self_review
            .note_check_result(&command, passed, explicit);
        if self.verification.active_verification.is_none() {
            self.record_observed_verification(&command, tool_call, result, outcome, binding);
            return;
        }
        let Some(active) = self.verification.active_verification.as_ref() else {
            return;
        };
        let record_index = active.record_index;
        let Some(record) = self.verification.verification_runs.get(record_index) else {
            return;
        };
        let normalized = normalize_verification_command(&command);
        let Some(check_index) = record.checks.iter().position(|check| {
            check.status != VerificationCheckStatus::Passed
                && normalize_verification_command(&check.command) == normalized
        }) else {
            return;
        };

        let (check_status, exit_code) = outcome;
        let retained_paths = active
            .last_check_snapshot
            .as_ref()
            .map(WorktreeSnapshot::paths)
            .unwrap_or_default();
        let snapshot =
            capture_worktree_snapshot_including(&self.project_root, &retained_paths).await;
        let workspace_changed = record.checks[check_index]
            .binding
            .as_ref()
            .is_some_and(|previous| previous != &binding)
            || match (active.last_check_snapshot.as_ref(), snapshot.as_ref()) {
                (Some(previous), Some(current)) => !previous.changed_paths(current).is_empty(),
                _ => false,
            };
        let binding_blocker = binding_terminal_reason(&binding);
        let failure_signature = matches!(
            check_status,
            VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut
        )
        .then(|| verification_failure_signature(&command, result, check_status));

        let base_reasoning = self.provider.reasoning();
        let available_reasoning_escalation = self.provider.reasoning_escalation();
        let Some(mut active) = self.verification.active_verification.take() else {
            return;
        };
        active.last_check_snapshot = snapshot;
        let mut recovery_event = None;
        if let Some(record) = self.verification.verification_runs.get_mut(record_index)
            && let Some(check) = record.checks.get_mut(check_index)
        {
            check.status = check_status;
            check.tool_call_id = Some(tool_call.id.clone());
            check.exit_code = exit_code;
            let now = crate::util::time::now_ms();
            check.completed_at_ms = Some(now);
            check.attempt_count = check.attempt_count.saturating_add(1);
            check.attempt_timestamps_ms.push(now);
            check.binding = Some(binding);

            if let Some(reason) = binding_blocker {
                let message = format!(
                    "Verification evidence for {command:?} could not be bound to the workspace: {}.",
                    reason.label()
                );
                check.terminal_reason_kind = Some(reason);
                record.terminal_reason = Some(message.clone());
                record.terminal_reason_kind = Some(reason);
                active.pending_blocker = Some(message);
            } else if check_status == VerificationCheckStatus::Passed {
                // Escalation is repair-local. Once the failed check is green,
                // subsequent verification bookkeeping returns to the user's
                // configured effort (or the bounded mechanical downgrade).
                active.reasoning_override = None;
                if active.last_failure_signature.take().is_some() && !workspace_changed {
                    active.unstable_observed = true;
                    recovery_event = Some(VerificationRecoveryEvent::UnstablePass {
                        command: command.clone(),
                    });
                }
                active.flaky_rerun_used = false;
            } else if let Some(signature) = failure_signature {
                check.last_failure_signature = Some(signature.clone());
                check.failure_signatures.push(signature.clone());
                let previous_signature = active.last_failure_signature.replace(signature.clone());
                match previous_signature {
                    None if record.repair_attempts >= MAX_VERIFICATION_REPAIR_ATTEMPTS => {
                        let reason = format!(
                            "Verification blocked: {command:?} failed after the run exhausted its {MAX_VERIFICATION_REPAIR_ATTEMPTS} focused repair attempts."
                        );
                        record.terminal_reason = Some(reason.clone());
                        record.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepairBudgetExhausted);
                        check.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepairBudgetExhausted);
                        active.pending_blocker = Some(reason);
                    }
                    None => {
                        record.repair_attempts = record.repair_attempts.saturating_add(1);
                        recovery_event = Some(VerificationRecoveryEvent::Repair {
                            command: command.clone(),
                            signature,
                            attempt: record.repair_attempts,
                            reasoning_escalation: None,
                        });
                    }
                    Some(previous) if !workspace_changed && previous == signature => {
                        let reason = format!(
                            "Verification blocked: {command:?} repeated the same deterministic failure ({signature}) without a workspace change."
                        );
                        record.terminal_reason = Some(reason.clone());
                        record.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepeatedDeterministicFailure);
                        check.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepeatedDeterministicFailure);
                        active.pending_blocker = Some(reason);
                    }
                    Some(_) if !workspace_changed && !active.flaky_rerun_used => {
                        active.flaky_rerun_used = true;
                        recovery_event = Some(VerificationRecoveryEvent::FlakyRerun {
                            command: command.clone(),
                            signature,
                        });
                    }
                    Some(_) if !workspace_changed => {
                        let reason = format!(
                            "Verification blocked: {command:?} remained unstable after its one bounded no-change rerun."
                        );
                        record.terminal_reason = Some(reason.clone());
                        record.terminal_reason_kind =
                            Some(VerificationTerminalReason::UnstableFailure);
                        check.terminal_reason_kind =
                            Some(VerificationTerminalReason::UnstableFailure);
                        active.pending_blocker = Some(reason);
                    }
                    Some(_) if record.repair_attempts >= MAX_VERIFICATION_REPAIR_ATTEMPTS => {
                        let reason = format!(
                            "Verification blocked: {command:?} still failed after {MAX_VERIFICATION_REPAIR_ATTEMPTS} focused repair attempts."
                        );
                        record.terminal_reason = Some(reason.clone());
                        record.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepairBudgetExhausted);
                        check.terminal_reason_kind =
                            Some(VerificationTerminalReason::RepairBudgetExhausted);
                        active.pending_blocker = Some(reason);
                    }
                    Some(_) => {
                        record.repair_attempts = record.repair_attempts.saturating_add(1);
                        active.flaky_rerun_used = false;
                        let reasoning_escalation = maybe_escalate_verification_reasoning(
                            &mut active,
                            record,
                            base_reasoning,
                            available_reasoning_escalation,
                            &signature,
                        );
                        recovery_event = Some(VerificationRecoveryEvent::Repair {
                            command: command.clone(),
                            signature,
                            attempt: record.repair_attempts,
                            reasoning_escalation,
                        });
                    }
                }
            }
        }
        self.verification.active_verification = Some(active);
        if let Some(event) = recovery_event {
            self.push_harness_note(&event.harness_note());
        }
    }

    fn record_observed_verification(
        &mut self,
        command: &str,
        tool_call: &ToolCall,
        result: &ToolOutput,
        outcome: (VerificationCheckStatus, Option<i32>),
        binding: VerificationBinding,
    ) {
        let Some(kind) = self.verification_kind_for_call(command, &tool_call.arguments) else {
            return;
        };
        let normalized = normalize_verification_command(command);
        let profile = VerificationProfile::resolve(&self.project_root, &self.config.verification);
        let check_name = profile
            .checks(kind)
            .iter()
            .find(|check| normalize_verification_command(&check.command) == normalized)
            .map(|check| check.name.clone())
            .unwrap_or_else(|| format!("Observed {} command", kind.label()));

        let (check_status, exit_code) = outcome;
        let binding_blocker = binding_terminal_reason(&binding);
        // A result the cross-process scheduler produced or reused carries the
        // attempt's key, which binds this session's own evidence to that shared
        // attempt instead of looking like an unexplained copy of it.
        let shared_job_key = shared_verification_job_key(result);
        let now = crate::util::time::now_ms();
        let failure_signature = matches!(
            check_status,
            VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut
        )
        .then(|| verification_failure_signature(command, result, check_status));
        let failure_signatures = failure_signature.iter().cloned().collect();
        let existing_index = self
            .verification
            .observed_verification_run_indices
            .get(&normalized)
            .copied()
            .filter(|index| {
                self.verification
                    .verification_runs
                    .get(*index)
                    .is_some_and(|run| {
                        run.checks.len() == 1
                            && normalize_verification_command(&run.checks[0].command) == normalized
                            && run.checks[0].binding.as_ref() == Some(&binding)
                    })
            });
        if let Some(existing) =
            existing_index.and_then(|index| self.verification.verification_runs.get_mut(index))
        {
            let check = &mut existing.checks[0];
            let previous_status = check.status;
            let previous_signature = check.last_failure_signature.clone();
            check.status = check_status;
            check.tool_call_id = Some(tool_call.id.clone());
            check.exit_code = exit_code;
            check.completed_at_ms = Some(now);
            check.attempt_count = check.attempt_count.saturating_add(1);
            check.attempt_timestamps_ms.push(now);
            check.delivered_binding = None;
            check.shared_job_key = shared_job_key.clone();
            if let Some(signature) = failure_signature.as_ref() {
                check.last_failure_signature = Some(signature.clone());
                check.failure_signatures.push(signature.clone());
            }
            let repeated_failure = matches!(
                previous_status,
                VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut
            ) && failure_signature.is_some()
                && previous_signature.as_ref() == failure_signature.as_ref();
            existing.status = if let Some(reason) = binding_blocker {
                check.terminal_reason_kind = Some(reason);
                existing.terminal_reason_kind = Some(reason);
                VerificationRunStatus::Blocked
            } else if repeated_failure {
                check.terminal_reason_kind =
                    Some(VerificationTerminalReason::RepeatedDeterministicFailure);
                existing.terminal_reason_kind =
                    Some(VerificationTerminalReason::RepeatedDeterministicFailure);
                existing.terminal_reason = Some(format!(
                    "Verification blocked: {command:?} repeated the same deterministic failure without an input change."
                ));
                VerificationRunStatus::Blocked
            } else if check_status == VerificationCheckStatus::Passed
                && matches!(
                    previous_status,
                    VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut
                )
            {
                existing.terminal_reason = Some(
                    "The check passed only after a no-change rerun and is unstable.".to_string(),
                );
                VerificationRunStatus::Unstable
            } else {
                observed_run_status(check_status)
            };
            existing.finished_at_ms = Some(now);
            existing.observed_final_workspace = (binding_blocker.is_none()
                && check_status != VerificationCheckStatus::Pending)
                .then_some(true);
            existing.delivered_workspace_binding = None;
            existing.shared_job_key = shared_job_key;
            return;
        }
        let terminal_reason_kind = binding_blocker;
        let run_status = if terminal_reason_kind.is_some() {
            VerificationRunStatus::Blocked
        } else {
            observed_run_status(check_status)
        };
        let record_index = self.verification.verification_runs.len();
        self.verification
            .verification_runs
            .push(VerificationRunRecord {
                kind,
                status: run_status,
                checks: vec![VerificationCheckRecord {
                    name: check_name,
                    command: command.to_string(),
                    status: check_status,
                    tool_call_id: Some(tool_call.id.clone()),
                    exit_code,
                    completed_at_ms: Some(now),
                    attempt_count: 1,
                    last_failure_signature: failure_signature,
                    binding: Some(binding),
                    delivered_binding: None,
                    attempt_timestamps_ms: vec![now],
                    failure_signatures,
                    terminal_reason_kind,
                    shared_job_key: shared_job_key.clone(),
                }],
                started_at_ms: now,
                finished_at_ms: Some(now),
                observed_final_workspace: (terminal_reason_kind.is_none()
                    && check_status != VerificationCheckStatus::Pending)
                    .then_some(true),
                workspace_changes_after_last_check: Vec::new(),
                repair_attempts: 0,
                reasoning_escalations: Vec::new(),
                terminal_reason: None,
                terminal_reason_kind,
                delivered_workspace_binding: None,
                shared_job_key,
            });
        self.verification
            .observed_verification_run_indices
            .insert(normalized, record_index);
    }

    fn record_skipped_profile(
        &mut self,
        kind: VerificationKind,
        checks: &[VerificationCheck],
        reason: VerificationTerminalReason,
    ) {
        let now = crate::util::time::now_ms();
        let mut record = VerificationRunRecord::running(kind, checks);
        record.status = verification_status_for_terminal_reason(reason);
        record.started_at_ms = now;
        record.finished_at_ms = Some(now);
        record.terminal_reason_kind = Some(reason);
        for check in &mut record.checks {
            check.terminal_reason_kind = Some(reason);
        }
        self.verification.verification_runs.push(record);
    }

    fn record_nonexecuted_verification(
        &mut self,
        command: &str,
        tool_call_id: Option<&str>,
        reason: VerificationTerminalReason,
        binding: VerificationBinding,
        message: &str,
    ) {
        let now = crate::util::time::now_ms();
        let normalized = normalize_verification_command(command);
        let active_index = self
            .verification
            .active_verification
            .as_ref()
            .map(|active| active.record_index)
            .filter(|index| {
                self.verification
                    .verification_runs
                    .get(*index)
                    .is_some_and(|record| {
                        record.checks.iter().any(|check| {
                            normalize_verification_command(&check.command) == normalized
                        })
                    })
            });
        if let Some(index) = active_index {
            if let Some(record) = self.verification.verification_runs.get_mut(index) {
                record.status = verification_status_for_terminal_reason(reason);
                record.finished_at_ms = Some(now);
                record.observed_final_workspace = None;
                record.terminal_reason = Some(message.to_string());
                record.terminal_reason_kind = Some(reason);
                if let Some(check) = record
                    .checks
                    .iter_mut()
                    .find(|check| normalize_verification_command(&check.command) == normalized)
                {
                    check.tool_call_id = tool_call_id.map(str::to_string);
                    check.completed_at_ms = Some(now);
                    check.binding = Some(binding);
                    check.terminal_reason_kind = Some(reason);
                }
            }
            if let Some(active) = self.verification.active_verification.as_mut() {
                active.pending_blocker = Some(message.to_string());
            }
            return;
        }

        let kind = self
            .verification_kind_for_command(command)
            .unwrap_or(VerificationKind::Test);
        self.verification
            .verification_runs
            .push(VerificationRunRecord {
                kind,
                status: verification_status_for_terminal_reason(reason),
                checks: vec![VerificationCheckRecord {
                    name: format!("Non-executed {} command", kind.label()),
                    command: command.to_string(),
                    status: VerificationCheckStatus::Pending,
                    tool_call_id: tool_call_id.map(str::to_string),
                    exit_code: None,
                    completed_at_ms: Some(now),
                    attempt_count: 0,
                    last_failure_signature: None,
                    binding: Some(binding),
                    delivered_binding: None,
                    attempt_timestamps_ms: Vec::new(),
                    failure_signatures: Vec::new(),
                    terminal_reason_kind: Some(reason),
                    shared_job_key: None,
                }],
                started_at_ms: now,
                finished_at_ms: Some(now),
                observed_final_workspace: None,
                workspace_changes_after_last_check: Vec::new(),
                repair_attempts: 0,
                reasoning_escalations: Vec::new(),
                terminal_reason: Some(message.to_string()),
                terminal_reason_kind: Some(reason),
                delivered_workspace_binding: None,
                shared_job_key: None,
            });
    }

    pub(super) fn verification_blocker(&self) -> Option<&str> {
        self.verification
            .active_verification
            .as_ref()
            .and_then(|active| active.pending_blocker.as_deref())
    }

    pub(super) async fn finish_verification_run(&mut self, result: &Result<AgentRunResult>) {
        if matches!(result, Ok(AgentRunResult::Waiting(_))) {
            return;
        }
        let Some(active) = self.verification.active_verification.take() else {
            self.finalization
                .finish_final_gate(VerificationRunStatus::Incomplete);
            return;
        };

        let checks = self
            .verification
            .verification_runs
            .get(active.record_index)
            .map(|record| {
                record
                    .checks
                    .iter()
                    .map(|check| (check.command.clone(), check.binding.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut delivered_bindings = Vec::with_capacity(checks.len());
        let mut bindings_fresh = !checks.is_empty();
        let mut delivery_blocker = None;
        for (command, recorded_binding) in checks {
            let command_cwd = recorded_binding
                .as_ref()
                .and_then(binding_command_cwd)
                .map(PathBuf::from)
                .unwrap_or_else(|| self.project_root.clone());
            let delivered =
                capture_verification_workspace_binding(&self.project_root, &command_cwd, &command)
                    .await;
            bindings_fresh &= bindings_are_fresh(recorded_binding.as_ref(), &delivered);
            if let VerificationBinding::Blocked { reason } = &delivered {
                delivery_blocker.get_or_insert(*reason);
            }
            delivered_bindings.push(delivered);
        }

        let final_snapshot = if let Some(last) = active.last_check_snapshot.as_ref() {
            capture_worktree_snapshot_including(&self.project_root, &last.paths()).await
        } else {
            None
        };
        let (snapshot_observed_final_workspace, changes) =
            match (active.last_check_snapshot.as_ref(), final_snapshot.as_ref()) {
                (Some(last), Some(final_snapshot)) => {
                    let changes = last.changed_paths(final_snapshot);
                    (Some(changes.is_empty()), changes)
                }
                _ => (None, Vec::new()),
            };
        let observed_final_workspace = if delivery_blocker.is_some() {
            None
        } else if delivered_bindings.is_empty() {
            snapshot_observed_final_workspace
        } else {
            Some(bindings_fresh && snapshot_observed_final_workspace.unwrap_or(true))
        };

        let Some(record) = self
            .verification
            .verification_runs
            .get_mut(active.record_index)
        else {
            return;
        };
        record.finished_at_ms = Some(crate::util::time::now_ms());
        record.observed_final_workspace = observed_final_workspace;
        record.workspace_changes_after_last_check = changes;
        for (check, delivered) in record.checks.iter_mut().zip(delivered_bindings) {
            check.delivered_binding = Some(delivered);
        }
        record.delivered_workspace_binding = record
            .checks
            .last()
            .and_then(|check| check.delivered_binding.clone());
        if let Some(reason) = delivery_blocker {
            record.terminal_reason_kind = Some(reason);
        }
        let any_failed = record.checks.iter().any(|check| {
            matches!(
                check.status,
                VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut
            )
        });
        let all_passed = !record.checks.is_empty()
            && record
                .checks
                .iter()
                .all(|check| check.status == VerificationCheckStatus::Passed);
        record.status = if delivery_blocker.is_some() {
            VerificationRunStatus::Blocked
        } else if active.pending_blocker.is_some() {
            record
                .terminal_reason_kind
                .map(verification_status_for_terminal_reason)
                .unwrap_or(VerificationRunStatus::Blocked)
        } else if any_failed {
            VerificationRunStatus::Failed
        } else if matches!(result, Ok(AgentRunResult::Interrupted(_))) {
            record.terminal_reason_kind = Some(VerificationTerminalReason::Interrupted);
            VerificationRunStatus::Interrupted
        } else if all_passed && active.unstable_observed {
            if record.terminal_reason.is_none() {
                record.terminal_reason =
                    Some("At least one check passed only after a no-change rerun.".to_string());
            }
            VerificationRunStatus::Unstable
        } else if all_passed && observed_final_workspace == Some(true) {
            VerificationRunStatus::Passed
        } else if all_passed && observed_final_workspace == Some(false) {
            VerificationRunStatus::Stale
        } else {
            VerificationRunStatus::Incomplete
        };
        match record.status {
            VerificationRunStatus::Passed | VerificationRunStatus::Unstable => {
                self.verification.after_edit_verification_pending = false;
            }
            VerificationRunStatus::Stale => {
                self.verification.after_edit_verification_pending = true;
                self.verification.after_edit_verification_injected = false;
            }
            _ => {}
        }
        self.finalization.finish_final_gate(record.status);
    }
}

fn verification_status_for_terminal_reason(
    reason: VerificationTerminalReason,
) -> VerificationRunStatus {
    match reason {
        VerificationTerminalReason::EnvironmentBlocked
        | VerificationTerminalReason::RepeatedDeterministicFailure
        | VerificationTerminalReason::RepairBudgetExhausted
        | VerificationTerminalReason::UnstableFailure => VerificationRunStatus::Blocked,
        VerificationTerminalReason::Cancelled | VerificationTerminalReason::Interrupted => {
            VerificationRunStatus::Interrupted
        }
        VerificationTerminalReason::Irrelevant
        | VerificationTerminalReason::PolicyDisabled
        | VerificationTerminalReason::UserSkipped
        | VerificationTerminalReason::Delegated => VerificationRunStatus::Incomplete,
    }
}

fn binding_terminal_reason(binding: &VerificationBinding) -> Option<VerificationTerminalReason> {
    match binding {
        VerificationBinding::Bound { .. } => None,
        VerificationBinding::Blocked { reason } => Some(*reason),
    }
}

fn verification_nonexecution_reason(
    result: &ToolOutput,
    status: ToolExecutionStatus,
) -> VerificationTerminalReason {
    if status == ToolExecutionStatus::Interrupted {
        return VerificationTerminalReason::Interrupted;
    }
    let message = result.rendered_summary().to_ascii_lowercase();
    if message.contains("prompt cancelled") || message.contains("request cancelled") {
        VerificationTerminalReason::Cancelled
    } else if message.contains("permission denied by user")
        || message.contains("denied for command")
    {
        VerificationTerminalReason::UserSkipped
    } else if status == ToolExecutionStatus::Skipped {
        VerificationTerminalReason::Interrupted
    } else {
        VerificationTerminalReason::EnvironmentBlocked
    }
}

/// Recognize only unambiguous imperative requests for conventionally named
/// shell checks. Quoted prose, conditional, and negative language stays unclassified.
fn requested_shell_checks(prompt: &str) -> HashSet<(String, String)> {
    let Some(words) = direct_check_request_words(prompt) else {
        return HashSet::new();
    };
    let mut checks = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        if index > 0 {
            let previous = words[index - 1]
                .trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase();
            let direct_question = previous == "you"
                && index >= 2
                && ["can", "could", "would"]
                    .iter()
                    .any(|word| words[index - 2].eq_ignore_ascii_case(word));
            if !matches!(previous.as_str(), "and" | "then" | "please") && !direct_question {
                continue;
            }
        }
        let mut shell = words[index + 1];
        let mut script = words[index + 2].trim_end_matches([',', '.', ';', ':', '?']);
        if let Some(unquoted_shell) = shell.strip_prefix('`') {
            let Some(unquoted_script) = script.strip_suffix('`') else {
                continue;
            };
            shell = unquoted_shell;
            script = unquoted_script;
        } else if let Some(quoted_script) = script.strip_prefix('`') {
            let Some(unquoted_script) = quoted_script.strip_suffix('`') else {
                continue;
            };
            script = unquoted_script;
        }
        if let Some(check) = direct_shell_check(&format!("{shell} {script}")) {
            checks.insert(check);
        }
    }
    checks
}

fn direct_check_request_words(prompt: &str) -> Option<Vec<&str>> {
    if prompt.contains(['\'', '"', '\n', '\r']) || prompt.contains("```") {
        return None;
    }
    if prompt.contains('?')
        && !["can you ", "could you ", "would you ", "please "]
            .iter()
            .any(|prefix| prompt.trim_start().to_ascii_lowercase().starts_with(prefix))
    {
        return None;
    }
    let words = prompt.split_whitespace().collect::<Vec<_>>();
    if words.iter().any(|word| {
        matches!(
            word.trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase()
                .as_str(),
            "not"
                | "no"
                | "never"
                | "without"
                | "unless"
                | "if"
                | "when"
                | "only"
                | "avoid"
                | "forbid"
                | "forbidden"
                | "prohibit"
                | "except"
                | "hypothetically"
                | "how"
                | "whether"
                | "why"
                | "what"
        )
    }) {
        return None;
    }
    Some(words)
}

fn requested_cargo_checks(prompt: &str) -> HashSet<String> {
    let lower = prompt.to_ascii_lowercase();
    // An explicit compile-only request can be followed by a clarification that
    // tests must not run. Keep that distinct from a prohibition on commands.
    let cleaned = if lower.contains("cargo test") && lower.contains("--no-run") {
        lower.replace("do not run the tests", "")
    } else {
        lower
    };
    let Some(words) = direct_check_request_words(&cleaned) else {
        return HashSet::new();
    };
    let mut checks = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        if index > 0 {
            let previous = words[index - 1]
                .trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase();
            let direct_question = previous == "you"
                && index >= 2
                && ["can", "could", "would"]
                    .iter()
                    .any(|word| words[index - 2].eq_ignore_ascii_case(word));
            let comma_after_directive = words[index - 1].ends_with(',')
                && words[..index].iter().any(|word| {
                    matches!(
                        word.trim_matches(|c: char| !c.is_ascii_alphabetic())
                            .to_ascii_lowercase()
                            .as_str(),
                        "fix"
                            | "implement"
                            | "update"
                            | "change"
                            | "edit"
                            | "build"
                            | "repair"
                            | "inspect"
                            | "review"
                            | "read"
                    )
                });
            if !matches!(previous.as_str(), "and" | "then" | "please")
                && !direct_question
                && !comma_after_directive
            {
                continue;
            }
        }
        let cargo = words[index + 1].trim_start_matches('`');
        let subcommand = words[index + 2].trim_end_matches([',', '.', ';', ':', '?', '`']);
        if cargo == "cargo" && matches!(subcommand, "test" | "check" | "build") {
            let no_run = subcommand == "test"
                && words[index + 3..]
                    .iter()
                    .take_while(|word| !matches!(**word, "and" | "then" | "&&" | "--"))
                    .any(|word| word.trim_matches(['`', '.', ',', ';', '?']) == "--no-run");
            checks.insert(if no_run { "test--no-run" } else { subcommand }.to_string());
        }
    }
    checks
}

/// Recognize a pair of checks governed by the same explicit `run` directive.
fn coordinated_requested_checks(prompt: &str) -> (HashSet<(String, String)>, HashSet<String>) {
    let Some(words) = direct_check_request_words(prompt) else {
        return (HashSet::new(), HashSet::new());
    };
    let explicit_cargo = requested_cargo_checks(prompt);
    let explicit_scripts = requested_shell_checks(prompt);
    let mut scripts = HashSet::new();
    let mut cargo = HashSet::new();
    for index in 0..words.len().saturating_sub(2) {
        if !words[index].eq_ignore_ascii_case("run") {
            continue;
        }
        let first = words[index + 1].trim_matches('`');
        let second = words[index + 2].trim_end_matches([',', '.', ';', ':', '?', '`']);
        if first == "cargo"
            && (explicit_cargo.contains(second)
                || (second == "test" && explicit_cargo.contains("test--no-run")))
        {
            let mut connector = index + 3;
            while words
                .get(connector)
                .is_some_and(|word| word.trim_matches('`').starts_with('-'))
            {
                connector += 1;
            }
            if words
                .get(connector)
                .is_some_and(|word| matches!(*word, "and" | "&&"))
                && let (Some(shell), Some(script)) =
                    (words.get(connector + 1), words.get(connector + 2))
                && !words
                    .get(connector + 3)
                    .is_some_and(|word| word.starts_with('-'))
                && !has_optional_qualifier(&words[connector + 3..])
                && let Some(check) = direct_shell_check(&format!(
                    "{} {}",
                    shell.trim_matches('`'),
                    script.trim_end_matches([',', '.', ';', ':', '?', '`'])
                ))
            {
                scripts.insert(check);
            }
        } else if let Some(check) = direct_shell_check(&format!("{first} {second}"))
            && explicit_scripts.contains(&check)
            && words
                .get(index + 3)
                .is_some_and(|word| matches!(*word, "and" | "&&"))
            && words
                .get(index + 4)
                .is_some_and(|word| word.trim_matches('`') == "cargo")
            && let Some(subcommand) = words.get(index + 5)
            && !has_optional_qualifier(&words[index + 6..])
        {
            let subcommand = subcommand.trim_end_matches([',', '.', ';', ':', '?', '`']);
            if matches!(subcommand, "test" | "check" | "build") {
                let no_run = subcommand == "test"
                    && words[index + 6..]
                        .iter()
                        .take_while(|word| !matches!(**word, "and" | "then" | "&&" | "--"))
                        .any(|word| word.trim_matches(['`', '.', ',', ';', '?']) == "--no-run");
                cargo.insert(if no_run { "test--no-run" } else { subcommand }.to_string());
            }
        }
    }
    (scripts, cargo)
}

fn has_optional_qualifier(words: &[&str]) -> bool {
    words.iter().take(3).any(|word| {
        word.trim_matches(|character: char| !character.is_ascii_alphabetic())
            .eq_ignore_ascii_case("optional")
    })
}

#[derive(Debug)]
struct VerificationShell {
    segments: Vec<crate::tool::VerificationShellSegment>,
    output_end: Option<String>,
}

impl VerificationShell {
    fn primary_check(&self) -> Option<usize> {
        self.segments
            .iter()
            .rposition(|segment| {
                classify_verification_check(&segment.arguments)
                    .is_some_and(|(kind, _)| kind == VerificationKind::Test)
            })
            .or_else(|| {
                self.segments
                    .iter()
                    .rposition(|segment| verification_check_format(&segment.arguments).is_some())
            })
    }

    fn can_observe_at(&self, index: usize) -> bool {
        let segment = &self.segments[index];
        !segment.status_masked
            || self.primary_check() == Some(index)
                && verification_check_format(&segment.arguments)
                    .is_some_and(|format| format != VerificationOutput::ExitStatus)
    }
}

fn verification_segments(command: &str) -> Option<VerificationShell> {
    let mut segments = crate::tool::verification_shell_segments(command)?;
    let mut masked_check = false;
    let mut last_output_marker = None;
    for (index, segment) in segments.iter().enumerate() {
        let arguments = &segment.arguments;
        let check = verification_check_format(arguments).is_some();
        let marker = if segment.piped_input {
            None
        } else {
            verification_output_marker(arguments)
        };
        let harmless = if segment.piped_input {
            verification_output_filter(arguments)
        } else {
            arguments.as_slice() == ["true"]
                || marker.is_some()
                || !masked_check && arguments.first().is_some_and(|word| word == "echo")
        };
        if !check && !harmless {
            // A literal separator allows a diagnostic after the check. Its
            // output cannot contribute evidence for the preceding test.
            let output_end = last_output_marker?;
            segments.truncate(index);
            return Some(VerificationShell {
                segments,
                output_end: Some(output_end),
            });
        }
        last_output_marker = marker.filter(|_| masked_check).map(str::to_string);
        masked_check |= check && segment.status_masked;
    }
    Some(VerificationShell {
        segments,
        output_end: None,
    })
}

fn verification_output_marker(arguments: &[String]) -> Option<&str> {
    let [echo, line] = arguments else {
        return None;
    };
    (echo == "echo"
        && line.len() >= 3
        && line.bytes().all(|byte| matches!(byte, b'-' | b'=' | b'_')))
    .then_some(line)
}

fn verification_output_filter(arguments: &[String]) -> bool {
    let [program, options @ ..] = arguments else {
        return false;
    };
    match program.as_str() {
        "cat" | "tee" => options.is_empty(),
        "head" | "tail" => match options {
            [] => true,
            [count] => count.strip_prefix('-').is_some_and(decimal_count),
            [flag, count] => flag == "-n" && decimal_count(count),
            _ => false,
        },
        "grep" | "rg" => match options {
            [pattern] => !pattern.starts_with('-'),
            [flag, _] => matches!(flag.as_str(), "-E" | "-F" | "-e"),
            [flag, marker, _] => matches!(flag.as_str(), "-E" | "-F") && marker == "--",
            _ => false,
        },
        _ => false,
    }
}

fn decimal_count(count: &str) -> bool {
    !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
}

pub(super) fn command_has_cargo_check(command: &str, expected: &str) -> bool {
    verification_segments(command).is_some_and(|shell| {
        shell.segments.iter().enumerate().any(|(index, segment)| {
            if !shell.can_observe_at(index) {
                return false;
            }
            let arguments = &segment.arguments;
            if expected == "test--no-run" {
                cargo_test_no_run_segment(arguments)
            } else {
                arguments.first().is_some_and(|word| word == "cargo")
                    && arguments.get(1).is_some_and(|word| word == expected)
                    && classify_verification_check(arguments).is_some()
            }
        })
    })
}

fn cargo_test_no_run_segment(segment: &[String]) -> bool {
    segment.first().is_some_and(|word| word == "cargo")
        && segment.get(1).is_some_and(|word| word == "test")
        && segment
            .iter()
            .skip(2)
            .take_while(|word| word.as_str() != "--")
            .any(|word| word == "--no-run")
        && !segment.iter().skip(2).any(|word| {
            matches!(
                word.as_str(),
                "--help" | "-h" | "--version" | "-V" | "--list"
            )
        })
}

pub(super) fn command_has_shell_check(command: &str, expected: &(String, String)) -> bool {
    verification_segments(command).is_some_and(|shell| {
        shell.segments.iter().enumerate().any(|(index, segment)| {
            shell.can_observe_at(index)
                && direct_shell_check(&segment.arguments.join(" ")).as_ref() == Some(expected)
        })
    })
}

/// Restrict inferred checks to one direct shell invocation, with no arguments
/// or shell operators. The actual result and workspace binding are still required.
pub(super) fn direct_shell_check(command: &str) -> Option<(String, String)> {
    let words = command.split_whitespace().collect::<Vec<_>>();
    let [shell, script] = words.as_slice() else {
        return None;
    };
    if !matches!(*shell, "sh" | "bash") {
        return None;
    }
    let script = script.strip_prefix("./").unwrap_or(script);
    let path = Path::new(script);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || !script
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'/'))
    {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    if !name.ends_with(".sh")
        || !(name == "check.sh"
            || name == "test.sh"
            || name.starts_with("check_")
            || name.starts_with("check-")
            || name.starts_with("test_")
            || name.starts_with("test-"))
    {
        return None;
    }
    Some((shell.to_string(), script.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerificationOutput {
    ExitStatus,
    CargoBuild,
    CargoTest,
    Unittest,
    Pytest,
}

fn observed_verification_kind(command: &str) -> Option<VerificationKind> {
    let mut result = None;
    for segment in verification_segments(command)?.segments {
        if let Some((kind, _)) = classify_verification_check(&segment.arguments) {
            if kind == VerificationKind::Test {
                return Some(kind);
            }
            result = Some(kind);
        }
    }
    result
}

fn classify_verification_check(
    arguments: &[String],
) -> Option<(VerificationKind, VerificationOutput)> {
    use VerificationKind::{Build, Test};
    use VerificationOutput::{CargoBuild, CargoTest, ExitStatus, Pytest, Unittest};

    let (binary, arguments) = arguments.split_first()?;
    let program = binary.rsplit('/').next()?;
    let args = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    // These flags exit without running a check, even with a zero exit status.
    if args.iter().any(|arg| {
        matches!(
            *arg,
            "--help"
                | "-h"
                | "--version"
                | "-V"
                | "--list"
                | "--no-run"
                | "--collect-only"
                | "--collectonly"
        )
    }) {
        return None;
    }
    Some(match (program, args.as_slice()) {
        ("cargo", ["test", ..]) => (Test, CargoTest),
        ("python" | "python3", ["-m", "unittest", ..]) => (Test, Unittest),
        ("pytest" | "py.test", _) | ("python" | "python3", ["-m", "pytest", ..]) => (Test, Pytest),
        ("cargo", ["nextest", "run", ..] | ["bench", ..])
        | ("go" | "deno" | "pnpm" | "yarn" | "bun", ["test", ..])
        | ("python" | "python3", ["-m", "doctest", ..])
        | ("npm", ["test", ..] | ["run", "test", ..])
        | ("node", ["--test", ..]) => (Test, ExitStatus),
        ("node", [script, ..]) if is_direct_node_test(script) => (Test, ExitStatus),
        ("cargo", ["build" | "check" | "clippy" | "doc", ..]) => (Build, CargoBuild),
        ("go", ["build" | "vet", ..])
        | ("npm" | "pnpm" | "yarn" | "bun", ["run", "build" | "lint", ..])
        | ("deno", ["check" | "lint", ..])
        | ("python" | "python3", ["-m", "build" | "compileall", ..]) => (Build, ExitStatus),
        ("cargo", ["fmt", args @ ..]) if args.contains(&"--check") => (Build, ExitStatus),
        _ => return None,
    })
}

// Direct scripts count only when their file name explicitly identifies a test.
// This observes an executed check; it neither authorizes execution nor proves a pass.
fn is_direct_node_test(script: &str) -> bool {
    let name = script.rsplit('/').next().unwrap_or(script);
    ["js", "mjs", "cjs"].iter().any(|extension| {
        name == format!("test.{extension}")
            || name.ends_with(&format!(".test.{extension}"))
            || name.ends_with(&format!(".spec.{extension}"))
    })
}

fn shared_verification_job_key(result: &ToolOutput) -> Option<String> {
    let ToolOutput::Command { rendered, .. } = result else {
        return None;
    };
    rendered.lines().find_map(|line| {
        let rest = line
            .trim()
            .strip_prefix(crate::verification_scheduler::SHARED_VERIFICATION_MARKER)?;
        rest.split_whitespace()
            .find_map(|field| field.strip_prefix("job="))
            .map(str::to_string)
    })
}

fn verification_check_outcome(
    command: &str,
    result: &ToolOutput,
    status: ToolExecutionStatus,
) -> (VerificationCheckStatus, Option<i32>) {
    match result {
        ToolOutput::Command {
            exit_code,
            timed_out,
            ..
        } if *timed_out => (VerificationCheckStatus::TimedOut, *exit_code),
        ToolOutput::Command {
            stdout,
            stderr,
            exit_code,
            ..
        } if *exit_code == Some(0) && status.is_success() => {
            (observed_check_output(command, stdout, stderr), *exit_code)
        }
        ToolOutput::Command { exit_code, .. } => (VerificationCheckStatus::Failed, *exit_code),
        _ if status.is_success() => (VerificationCheckStatus::Passed, None),
        _ => (VerificationCheckStatus::Failed, None),
    }
}

fn observed_run_status(check: VerificationCheckStatus) -> VerificationRunStatus {
    match check {
        VerificationCheckStatus::Pending => VerificationRunStatus::Incomplete,
        VerificationCheckStatus::Passed => VerificationRunStatus::Passed,
        VerificationCheckStatus::Failed | VerificationCheckStatus::TimedOut => {
            VerificationRunStatus::Failed
        }
    }
}

fn verification_check_format(arguments: &[String]) -> Option<VerificationOutput> {
    classify_verification_check(arguments)
        .map(|(_, format)| format)
        .or_else(|| {
            (cargo_test_no_run_segment(arguments)
                || direct_shell_check(&arguments.join(" ")).is_some())
            .then_some(VerificationOutput::ExitStatus)
        })
}

fn observed_check_output(command: &str, stdout: &str, stderr: &str) -> VerificationCheckStatus {
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let Some(shell) = verification_segments(command) else {
        return Passed;
    };
    let (stdout, stderr) = if let Some(marker) = &shell.output_end {
        let boundary = format!("\n{marker}\n");
        let Some((before, _)) = stdout.split_once(&boundary) else {
            return Pending;
        };
        (before, "")
    } else {
        (stdout, stderr)
    };
    let primary_index = shell.primary_check();
    let mut primary_status = Passed;
    for (index, segment) in shell.segments.iter().enumerate() {
        let Some(format) = verification_check_format(&segment.arguments) else {
            continue;
        };
        let summary = verification_output_summary(format, stdout, stderr);
        if summary == Some(Failed) {
            return Failed;
        }
        if segment.status_masked && primary_index == Some(index) {
            // A shared summary cannot identify which of two invocations of
            // the same runner emitted it.
            let same_format = shell
                .segments
                .iter()
                .filter(|other| verification_check_format(&other.arguments) == Some(format))
                .count();
            if summary.is_none() || same_format > 1 {
                primary_status = Pending;
            }
        }
    }
    primary_status
}

fn verification_output_summary(
    format: VerificationOutput,
    stdout: &str,
    stderr: &str,
) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed};

    let mut result = None;
    let mut unittest_count = false;
    for line in stdout.lines().chain(stderr.lines()).map(str::trim) {
        if matches!(
            format,
            VerificationOutput::CargoBuild | VerificationOutput::CargoTest
        ) && (line.starts_with("error:") || line.starts_with("error["))
        {
            return Some(Failed);
        }
        let summary = match format {
            VerificationOutput::ExitStatus => return None,
            VerificationOutput::CargoBuild => {
                (line.starts_with("Finished ") && line.contains("profile")).then_some(Passed)
            }
            VerificationOutput::CargoTest => line
                .strip_prefix("test result: ")
                .and_then(|summary| summary.split_once(". "))
                .and_then(|(status, counts)| {
                    counts.split_whitespace().next()?.parse::<u64>().ok()?;
                    match status {
                        "ok" => Some(Passed),
                        "FAILED" => Some(Failed),
                        _ => None,
                    }
                }),
            VerificationOutput::Unittest => {
                if let Some(count) = line
                    .strip_prefix("Ran ")
                    .and_then(|rest| rest.split_once(' '))
                    .filter(|(_, rest)| {
                        rest.starts_with("test in ") || rest.starts_with("tests in ")
                    })
                    .and_then(|(count, _)| count.parse::<u64>().ok())
                {
                    unittest_count = count > 0;
                }
                match line {
                    "OK" if unittest_count => Some(Passed),
                    line if unittest_count && line.starts_with("OK (") => Some(Passed),
                    line if unittest_count && line.starts_with("FAILED (") => Some(Failed),
                    _ => None,
                }
            }
            VerificationOutput::Pytest => pytest_output_summary(line),
        };
        if summary == Some(Failed) {
            return summary;
        }
        result = summary.or(result);
    }
    result
}

fn pytest_output_summary(line: &str) -> Option<VerificationCheckStatus> {
    use VerificationCheckStatus::{Failed, Passed};

    let (counts, elapsed) = line.trim_matches('=').trim().rsplit_once(" in ")?;
    elapsed.strip_suffix('s')?.parse::<f64>().ok()?;
    let mut result = None;
    for field in counts.split(',').map(str::trim) {
        let (count, label) = field.split_once(' ')?;
        if count.parse::<u64>().ok()? == 0 {
            continue;
        }
        match label {
            "failed" | "error" | "errors" => return Some(Failed),
            "passed" | "skipped" | "xfailed" | "xpassed" => result = Some(Passed),
            _ => {}
        }
    }
    result
}

fn maybe_escalate_verification_reasoning(
    active: &mut ActiveVerificationRun,
    record: &mut VerificationRunRecord,
    from: ReasoningSelection,
    to: Option<ReasoningSelection>,
    failure_signature: &str,
) -> Option<VerificationReasoningEscalation> {
    if active.reasoning_override.is_some() {
        return None;
    }
    let to = to?;
    let escalation = VerificationReasoningEscalation {
        from,
        to,
        repair_attempt: record.repair_attempts,
        failure_signature: failure_signature.to_string(),
        occurred_at_ms: crate::util::time::now_ms(),
    };
    active.reasoning_override = Some(to);
    record.reasoning_escalations.push(escalation.clone());
    Some(escalation)
}

fn verification_failure_signature(
    command: &str,
    result: &ToolOutput,
    status: VerificationCheckStatus,
) -> String {
    let diagnostic = match result {
        ToolOutput::Command { rendered, .. } => rendered.as_str(),
        ToolOutput::Text(text) => text.as_str(),
        _ => result.rendered_summary(),
    };
    let normalized = normalize_failure_diagnostic(diagnostic);
    let input = format!("{command}\0{}\0{normalized}", status.label());
    blake3::hash(input.as_bytes()).to_hex()[..16].to_string()
}

fn normalize_failure_diagnostic(diagnostic: &str) -> String {
    let mut normalized = String::with_capacity(diagnostic.len().min(8_000));
    let mut in_digits = false;
    let mut in_whitespace = false;
    for ch in diagnostic.chars().take(8_000) {
        if ch.is_ascii_digit() {
            if !in_digits {
                normalized.push('#');
            }
            in_digits = true;
            in_whitespace = false;
        } else if ch.is_whitespace() {
            if !in_whitespace && !normalized.is_empty() {
                normalized.push(' ');
            }
            in_digits = false;
            in_whitespace = true;
        } else {
            normalized.push(ch.to_ascii_lowercase());
            in_digits = false;
            in_whitespace = false;
        }
    }
    normalized.trim().to_string()
}

pub(super) fn bash_command(arguments: &str) -> Option<String> {
    let value = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
    value
        .get("command")?
        .as_str()
        .map(str::trim)
        .map(str::to_string)
}

fn bash_command_cwd(project_root: &Path, arguments: &str) -> PathBuf {
    let workdir = serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| value.get("workdir")?.as_str().map(str::to_owned));
    workdir.map_or_else(
        || project_root.to_path_buf(),
        |workdir| {
            let path = PathBuf::from(workdir);
            if path.is_absolute() {
                path
            } else {
                project_root.join(path)
            }
        },
    )
}

fn binding_command_cwd(binding: &VerificationBinding) -> Option<&str> {
    match binding {
        VerificationBinding::Bound { identity, .. } => Some(&identity.command_cwd),
        VerificationBinding::Blocked { .. } => None,
    }
}

fn binding_matches_background_start(binding: &VerificationBinding, started_cwd: &Path) -> bool {
    match binding {
        VerificationBinding::Bound { identity, .. } => {
            Path::new(&identity.command_cwd) == started_cwd
        }
        VerificationBinding::Blocked { .. } => true,
    }
}

fn bindings_are_fresh(
    recorded: Option<&VerificationBinding>,
    delivered: &VerificationBinding,
) -> bool {
    matches!(
        (recorded, delivered),
        (
            Some(VerificationBinding::Bound { digest: recorded, .. }),
            VerificationBinding::Bound { digest: delivered, .. }
        ) if recorded == delivered
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requested_checks_require_an_unambiguous_direct_human_request() {
        assert_eq!(
            requested_shell_checks(
                "Read the spec, implement it, and run sh check_task_todo.sh before finishing."
            ),
            HashSet::from([("sh".to_string(), "check_task_todo.sh".to_string())])
        );
        assert_eq!(
            requested_shell_checks("Read `source.rs` and run `sh check_task.sh`."),
            HashSet::from([("sh".to_string(), "check_task.sh".to_string())])
        );
        assert_eq!(
            requested_shell_checks("Could you run sh check_task.sh?"),
            HashSet::from([("sh".to_string(), "check_task.sh".to_string())])
        );
        for prompt in [
            "Do not run sh check_task_todo.sh",
            "Never run sh check_task_todo.sh",
            "No commands, and run sh check_task_todo.sh",
            "Explain how to run sh check_task_todo.sh",
            "How would you run sh check_task_todo.sh?",
            "Could you explain how would you run sh check_task_todo.sh?",
            "The log says \"run sh check_task_todo.sh\"",
            "The log says `run sh check_task_todo.sh`",
            "Explain the following log:\nrun sh check_task_todo.sh",
            "Run sh check_task_todo.sh only on Linux",
            "Run sh check_task_todo.sh if the user approves",
            "Run sh deploy.sh",
        ] {
            assert!(requested_shell_checks(prompt).is_empty(), "{prompt}");
        }
        for command in [
            "sh check_task_todo.sh --help",
            "sh check_task_todo.sh || true",
            "sh check_task_todo.sh | cat",
            "sh ../check_task_todo.sh",
            "bash -c 'sh check_task_todo.sh'",
            "sh checkout.sh",
        ] {
            assert!(direct_shell_check(command).is_none(), "{command}");
        }
    }

    #[test]
    fn direct_cargo_requests_are_distinguished_from_explanations() {
        assert_eq!(
            requested_cargo_checks(
                "Fix the feature, run cargo test --locked and run sh check_task.sh."
            ),
            HashSet::from(["test".to_string()])
        );
        assert_eq!(
            requested_cargo_checks("Run `cargo test --locked` and run cargo check."),
            HashSet::from(["test".to_string(), "check".to_string()])
        );
        for prompt in [
            "Do not run cargo test",
            "Explain how to run cargo test",
            "Run cargo test only on Linux",
            "The log says `run cargo test`",
            "The log says, run cargo test",
        ] {
            assert!(requested_cargo_checks(prompt).is_empty(), "{prompt}");
        }
        assert!(command_has_cargo_check("cargo test --locked", "test"));
        assert!(!command_has_cargo_check("cargo test --no-run", "test"));
        assert!(!command_has_cargo_check("cargo test || true", "test"));
        let script = ("sh".to_string(), "check_task.sh".to_string());
        let combined = "cargo test --locked && sh check_task.sh";
        assert!(command_has_cargo_check(combined, "test"));
        assert!(command_has_shell_check(combined, &script));
        assert!(command_has_cargo_check(
            "RUSTFLAGS=-Dwarnings cargo test && echo done",
            "test"
        ));
        assert!(!command_has_shell_check(
            "exit 0 && sh check_task.sh",
            &script
        ));
        assert!(!command_has_shell_check(
            "sh check_task.sh || true",
            &script
        ));
    }

    #[test]
    fn cargo_compile_only_request_is_not_a_test_run() {
        assert_eq!(
            requested_cargo_checks(
                "Run cargo test --no-run and report the result; do not run the tests."
            ),
            HashSet::from(["test--no-run".to_string()])
        );
        assert_eq!(
            requested_cargo_checks("Run cargo test --locked --no-run."),
            HashSet::from(["test--no-run".to_string()])
        );
        assert!(command_has_cargo_check(
            "cargo test --no-run",
            "test--no-run"
        ));
        assert!(command_has_cargo_check(
            "cargo test --no-run 2>&1",
            "test--no-run"
        ));
        assert!(!command_has_cargo_check(
            "cargo test --no-run 2>&1 | tail -40",
            "test--no-run"
        ));
        assert!(!command_has_cargo_check("cargo test --no-run", "test"));
        assert!(!command_has_cargo_check(
            "cargo test -- --no-run",
            "test--no-run"
        ));
        assert!(!command_has_cargo_check(
            "cargo test --no-run --help",
            "test--no-run"
        ));
        assert!(requested_cargo_checks("Do not run cargo test --no-run.").is_empty());
    }

    #[test]
    fn coordinated_check_requests_share_the_run_directive() {
        let script = HashSet::from([("sh".to_string(), "check_task.sh".to_string())]);
        let cargo = HashSet::from(["test".to_string()]);
        for prompt in [
            "Fix the feature, run cargo test --locked and sh check_task.sh.",
            "Run `cargo test --locked` and `sh check_task.sh`.",
            "Implement optional mode, run cargo test and sh check_task.sh.",
        ] {
            let (scripts, _) = coordinated_requested_checks(prompt);
            assert_eq!(scripts, script, "{prompt}");
        }
        let (_, requested_cargo) =
            coordinated_requested_checks("Run sh check_task.sh and cargo test before finishing.");
        assert_eq!(requested_cargo, cargo);
        let (scripts, _) =
            coordinated_requested_checks("Run cargo test --no-run and sh check_task.sh.");
        assert_eq!(scripts, script);
        let (_, compile_only) =
            coordinated_requested_checks("Run sh check_task.sh and cargo test --no-run.");
        assert_eq!(compile_only, HashSet::from(["test--no-run".to_string()]));
        for prompt in [
            "Explain how to run cargo test and sh check_task.sh.",
            "Run cargo test and sh check_task.sh only on Linux.",
            "Run cargo test and sh check_task.sh is optional.",
            "The log says run cargo test and sh check_task.sh.",
        ] {
            let (scripts, cargo) = coordinated_requested_checks(prompt);
            assert!(scripts.is_empty() && cargo.is_empty(), "{prompt}");
        }
    }

    #[test]
    fn bash_command_requires_the_structured_command_field() {
        assert_eq!(
            bash_command(r#"{"command":" cargo test "}"#),
            Some("cargo test".to_string())
        );
        assert_eq!(bash_command(r#"{"cmd":"cargo test"}"#), None);
        assert_eq!(bash_command("not-json"), None);
    }

    #[test]
    fn compound_commands_are_classified_as_observed_verification() {
        assert_eq!(
            observed_verification_kind(
                "cargo fmt --all -- --check && cargo test --locked settings_ -- --nocapture"
            ),
            Some(VerificationKind::Test)
        );
        assert_eq!(
            observed_verification_kind("RUSTFLAGS=-Dwarnings cargo clippy --all-targets"),
            Some(VerificationKind::Build)
        );
        assert_eq!(
            observed_verification_kind("cargo fmt --all -- --check"),
            Some(VerificationKind::Build)
        );
        assert_eq!(observed_verification_kind("cargo fmt --all"), None);
        assert_eq!(observed_verification_kind("echo 'cargo test'"), None);
        assert_eq!(
            observed_verification_kind("echo 'skip && cargo test'"),
            None
        );
        for command in [
            "cargo test || true",
            "true || cargo test",
            "cargo test && echo done || true",
            "echo $(cargo test)",
            "cargo test &",
            "cargo test\necho done",
            "exit 0 && cargo test",
            "exec true && cargo test",
            "echo skip # && cargo test",
            "cargo fmt --check # && cargo test",
            "cargo test --help",
            "cargo test --no-run",
            "cargo test -- --list",
            "cargo nextest list",
            "pytest --collect-only",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn piped_and_sequential_test_commands_use_their_observed_summaries() {
        let cargo =
            r#"cargo test --locked 2>&1 | grep -E "^(test result|error|failures:)" | head -40"#;
        let clippy_and_cargo = r#"cargo clippy --all-targets --all-features -- -D warnings 2>&1 | grep -E "^(error|warning)" | head; cargo test --locked 2>&1 | grep -E "^(test result|error\[|failures:)" | head -20"#;
        let unit = r#"python3 -m unittest -v 2>&1 | tail -6; echo "---"; python3 -c "import calc; print(calc.subtract.__doc__)""#;
        let pytest_and_unit = r#"python3 -m pytest -q 2>&1 | tail -20; echo "---"; python3 -m unittest -v 2>&1 | tail -20"#;
        let cargo_output = "test result: ok. 4914 passed; 0 failed\n\
                            test result: ok. 38 passed; 0 failed\n";
        for (command, output) in [
            (cargo, cargo_output),
            (clippy_and_cargo, cargo_output),
            ("cargo test; true", cargo_output),
            (
                unit,
                "Ran 2 tests in 0.000s\n\nOK\n---\nReturn a minus b.\n",
            ),
            (
                pytest_and_unit,
                "python3: No module named pytest\n---\nRan 2 tests in 0.000s\n\nOK\n",
            ),
            (
                "python -m pytest -q | tail -20",
                "2 passed, 1 warning in 0.12s",
            ),
            ("npm test", ""),
        ] {
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test)
            );
            assert_eq!(
                observed_check_output(command, output, ""),
                VerificationCheckStatus::Passed,
                "{command}"
            );
        }

        assert!(command_has_cargo_check(
            "cargo check && cargo test",
            "check"
        ));
        assert!(!command_has_cargo_check("cargo check; cargo test", "check"));
        assert!(command_has_cargo_check(cargo, "test"));
        assert_eq!(
            observed_check_output(
                cargo,
                "test result: ok. 5 passed; 0 failed\n\
                 test result: FAILED. 0 passed; 1 failed\n",
                "",
            ),
            VerificationCheckStatus::Failed,
        );
        for (command, output) in [
            (cargo, "no test summary was captured"),
            (unit, "no test summary\n---\nRan 2 tests in 0.000s\n\nOK\n"),
            ("npm test | tail -20", "a script ran"),
        ] {
            assert_eq!(
                observed_check_output(command, output, ""),
                VerificationCheckStatus::Pending,
                "{command}"
            );
        }
    }

    #[test]
    fn node_verification_requires_a_test_runner_or_explicit_test_filename() {
        for command in [
            "node test.mjs",
            "node ./test.js && echo done",
            "env CI=1 /usr/local/bin/node tests/parser.test.cjs",
            "node tests/parser.spec.mjs",
            "node --test",
            "node --test tests/",
        ] {
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
        }
        for command in [
            "node app.mjs",
            "node -e 'console.log(1)'",
            "node --input-type=module -",
            "echo 'node test.mjs'",
            "node test.mjs.backup",
            "node contest.js",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn failure_signature_ignores_volatile_numbers_but_not_diagnostics() {
        let first = ToolOutput::Text("failed at line 41 after 1.2s: expected alpha".to_string());
        let second = ToolOutput::Text("failed at line 92 after 8.7s: expected alpha".to_string());
        let changed = ToolOutput::Text("failed at line 92 after 8.7s: expected beta".to_string());

        assert_eq!(
            verification_failure_signature("cargo test", &first, VerificationCheckStatus::Failed,),
            verification_failure_signature("cargo test", &second, VerificationCheckStatus::Failed,)
        );
        assert_ne!(
            verification_failure_signature("cargo test", &second, VerificationCheckStatus::Failed,),
            verification_failure_signature("cargo test", &changed, VerificationCheckStatus::Failed,)
        );
    }
}
