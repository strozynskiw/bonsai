mod checks;
pub(super) mod command_changes;
pub(super) mod workspace;

use super::*;
use crate::output::ToolExecutionStatus;
use crate::verification::{
    CheckHistory, Instability, VerificationBinding, VerificationCheck, VerificationCheckRecord,
    VerificationCheckStatus, VerificationKind, VerificationProfile,
    VerificationReasoningEscalation, VerificationRunRecord, VerificationRunStatus,
    VerificationTerminalReason, VerificationWorkflow, VerifyAfterEdit, command_key,
};
pub(crate) use checks::checkout_check_status;
#[cfg(test)]
use checks::direct_shell_check;
#[cfg(test)]
use checks::observed_check_output;
use checks::{
    CheckAfterEdits, DefaultMembers, coordinated_requested_checks, is_pass_of, is_run_of,
    observed_run_status, observed_verification_kind, requested_cargo_checks,
    requested_shell_checks, shared_verification_job_key, verification_check_outcome,
};
pub(super) use checks::{command_has_cargo_check, command_has_shell_check};

const MAX_VERIFICATION_REPAIR_ATTEMPTS: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckSource {
    Command,
    BeforeDiff,
}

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
    KnownUnstable {
        command: String,
        signature: String,
        instability: Instability,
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
            Self::KnownUnstable {
                command,
                signature,
                instability,
            } => format!(
                "Typed verification recovery event: known_unstable\n\
                 - Command: {command}\n\
                 - Failure signature: {signature}\n\
                 This check is unstable: {instability}. Rerun this exact command once without editing. A pass will be recorded as unstable; if it fails again, you can repair it."
            ),
            Self::UnstablePass { command } => format!(
                "Typed verification recovery event: unstable_pass\n\
                 - Command: {command}\n\
                 The check passed on a no-change rerun after failing. Report it as unstable, continue only with remaining configured checks, and do not claim stable verification."
            ),
        }
    }
}

/// `prompt`, followed by what `history` says about `checks`.
fn with_advice(prompt: &str, history: &CheckHistory, checks: &[VerificationCheck]) -> String {
    match history.advice(checks) {
        Some(advice) => format!("{prompt}\n\n{advice}"),
        None => prompt.to_string(),
    }
}

struct ObservedAttempt {
    status: VerificationCheckStatus,
    exit_code: Option<i32>,
    binding_blocker: Option<VerificationTerminalReason>,
    shared_job_key: Option<String>,
    failure_signature: Option<String>,
    now: i64,
}

/// The project's own checks, to recognize them however a command is written.
struct ConfiguredChecks {
    checks: Vec<VerificationCheck>,
    members: DefaultMembers,
}

impl ConfiguredChecks {
    fn of(agent: &Agent) -> Self {
        let config = &agent.config.verification;
        let VerificationProfile { tests, builds, .. } =
            VerificationProfile::resolve(&agent.project_root, config);
        Self {
            checks: tests.into_iter().chain(builds).collect(),
            members: DefaultMembers::of(&agent.project_root),
        }
    }

    /// How the project writes the check that `command` runs.
    fn name_of(&self, command: &str) -> Option<&str> {
        self.checks
            .iter()
            .map(|check| check.command.as_str())
            .find(|check| is_run_of(command, check, self.members))
    }
}

/// The files that changed since the check after edits was last reset.
#[derive(Debug)]
pub(crate) enum ChangedInputs {
    Known(std::collections::BTreeSet<String>),
    /// Something changed that no tool could name.
    Unknown,
}

impl Default for ChangedInputs {
    fn default() -> Self {
        Self::Known(std::collections::BTreeSet::new())
    }
}

impl ChangedInputs {
    /// `paths` changed. None of them means that they are not known.
    fn add(&mut self, paths: &[String]) {
        if paths.is_empty() {
            *self = Self::Unknown;
        } else if let Self::Known(files) = self {
            files.extend(paths.iter().cloned());
        }
    }

    pub(super) fn add_unknown(&mut self) {
        *self = Self::Unknown;
    }
}

impl Agent {
    pub(super) async fn verification_workspace_binding(
        &self,
        command_cwd: &Path,
        command: &str,
    ) -> VerificationBinding {
        capture_verification_workspace_binding(
            &self.project_root,
            command_cwd,
            command,
            self.workspace_capture(),
        )
        .await
    }

    /// Git can run filters that the repository configured, so it takes part
    /// only once the project is trusted.
    pub(super) fn workspace_capture(&self) -> WorkspaceCapture {
        self.workspace_trust.into()
    }

    pub(super) fn verification_is_active(&self) -> bool {
        self.verification.active_verification.is_some()
    }

    /// The user asked for this run, so an earlier identical failure does not
    /// stop it: the cause may be outside the files Bonsai compares.
    fn reports_check_failures(&self) -> bool {
        self.verification
            .active_verification
            .as_ref()
            .is_some_and(|active| active.on_failure == CheckFailurePolicy::Report)
    }

    pub(super) fn verification_reasoning_for_request(&self) -> Option<ReasoningSelection> {
        self.verification
            .active_verification
            .as_ref()?
            .reasoning_override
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
            self.verification.checks_declined = false;
        }
        self.verification.requested_check_goal_id = goal_id.map(str::to_owned);
        self.add_requested_shell_checks(prompt);
    }

    pub(super) fn add_requested_shell_checks(&mut self, prompt: &str) {
        let lower = prompt.to_ascii_lowercase();
        let mentions = |phrases: &[&str]| phrases.iter().any(|phrase| lower.contains(phrase));
        self.verification.checks_declined |= mentions(&[
            "do not run",
            "don't run",
            "never run",
            "no commands",
            "without running",
            "without testing",
            "skip the test",
            "skip tests",
        ]);
        if super::completion::supersedes_goal(prompt)
            || mentions(&[
                "not run",
                "don't run",
                "never run",
                "no commands",
                "without running",
                "stop that",
                "instead",
            ])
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
            .or_else(|| checks::masked_test_attempt(command).then_some(VerificationKind::Test))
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

    /// Identify evidence only. Authorization and execution always see the
    /// entire original tool call, including any review commands.
    fn verification_observation(&self, arguments: &str) -> Option<(String, CheckSource)> {
        let args = serde_json::from_str::<serde_json::Value>(arguments).ok()?;
        let command = args.get("command")?.as_str()?;
        if self.verification.active_verification.is_none()
            && let Some(check) =
                checks::configured_check_before_diff(command, self.verification_config())
        {
            return Some((check.to_owned(), CheckSource::BeforeDiff));
        }
        Some((command.to_owned(), CheckSource::Command))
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
            let Some((command, _)) = self.verification_observation(&call.arguments) else {
                continue;
            };
            if self
                .verification_kind_for_call(&command, &call.arguments)
                .is_none()
            {
                continue;
            }
            let command_cwd = self.bash_execution_cwd(call).await;
            let binding = self
                .verification_workspace_binding(&command_cwd, &command)
                .await;
            self.verification
                .pending_verification_bindings
                .insert(call.id.clone(), binding.clone());
            if !self.reports_check_failures() && self.has_deterministic_failure(&command, &binding)
            {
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

    async fn bash_execution_cwd(&self, call: &ToolCall) -> PathBuf {
        let fallback = bash_command_cwd(&self.project_root, &call.arguments);
        match (
            serde_json::from_str(&call.arguments),
            self.tool_registry.get("bash"),
        ) {
            (Ok(arguments), Some(tool)) => tool.execution_cwd(&arguments).await.unwrap_or(fallback),
            _ => fallback,
        }
    }

    /// Reset to a focused coding context and arm typed verification evidence.
    pub(crate) async fn begin_verification_run(
        &mut self,
        kind: VerificationKind,
        checks: &[VerificationCheck],
        prompt: &str,
    ) {
        let history = self.check_history().await;
        let prompt = with_advice(prompt, &history, checks);
        self.begin_focused_coding_run(&prompt, TaskCompletionContract::verification_action())
            .await;
        self.arm_verification_record(kind, checks, CheckFailurePolicy::Repair);
        if let Some(active) = &mut self.verification.active_verification {
            active.history = history;
        }
    }

    /// What earlier runs of this project's checks say. Nothing without a stored
    /// session, such as in a subagent.
    pub(super) async fn check_history(&self) -> CheckHistory {
        let (Some(storage), Some(session)) = (&self.session_storage, self.parent_session_id())
        else {
            return CheckHistory::default();
        };
        match storage.past_checks(session).await {
            Ok(checks) => {
                let configured = ConfiguredChecks::of(self);
                CheckHistory::new(checks.into_iter().map(|mut check| {
                    if let Some(name) = configured.name_of(&check.command) {
                        check.command = name.to_owned();
                    }
                    check
                }))
            }
            Err(err) => {
                tracing::warn!(%err, "earlier check runs are not available");
                CheckHistory::default()
            }
        }
    }

    /// Arm evidence for a run that only reports: no repair, rerun or blocker.
    pub(super) fn arm_check_report(
        &mut self,
        kind: VerificationKind,
        checks: &[VerificationCheck],
    ) {
        self.arm_verification_record(kind, checks, CheckFailurePolicy::Report);
    }

    fn arm_verification_record(
        &mut self,
        kind: VerificationKind,
        checks: &[VerificationCheck],
        on_failure: CheckFailurePolicy,
    ) {
        if let Some(active) = self.verification.active_verification.take()
            && let Some(record) = self
                .verification
                .verification_runs
                .get_mut(active.record_index)
        {
            record.status = VerificationRunStatus::Interrupted;
            record.finished_at_ms = Some(crate::util::time::now_ms());
        }
        // A detached result during this workflow must not update a row
        // preceding the active check or move that check out from under it.
        self.begin_verification_observation_window();
        let record_index = self.verification.verification_runs.len();
        self.verification
            .verification_runs
            .push(VerificationRunRecord::running(kind, checks));
        self.verification.active_verification = Some(ActiveVerificationRun {
            record_index,
            focused: None,
            history: CheckHistory::default(),
            on_failure,
            last_check_snapshot: None,
            last_failure_signature: None,
            flaky_rerun_used: false,
            rechecks_unstable: false,
            unstable_observed: false,
            reasoning_override: None,
            pending_blocker: None,
        });
    }

    pub(super) fn reset_after_edit_verification(&mut self) {
        self.verification.after_edit_verification_pending = false;
        self.verification.after_edit_verification_injected = false;
        self.verification.affected_packages_noted = false;
        self.verification.changed_inputs = ChangedInputs::default();
    }

    pub(super) fn note_typed_verification_worthy_mutation(&mut self, paths: Vec<String>) {
        self.note_issue_paths(&paths);
        let relevant = self.verification_relevant_mutation_paths(&paths);
        if paths.is_empty() || !relevant.is_empty() {
            self.mark_latest_verification_stale(&relevant, None);
            self.verification.checked_final_files = None;
            self.verification.changed_inputs.add(&relevant);
            self.note_completion_verification_relevant_mutation();
            self.verification.after_edit_verification_pending = true;
        }
        self.self_review.note_typed_mutation(paths);
        self.note_completion_workspace_mutation();
    }

    /// `checked_by` names the call whose own check already saw these changes.
    pub(super) fn note_bash_window_verification_worthy_mutation(
        &mut self,
        paths: Vec<String>,
        checked_by: Option<&str>,
    ) {
        self.note_issue_paths(&paths);
        let relevant = self.verification_relevant_mutation_paths(&paths);
        if paths.is_empty() || !relevant.is_empty() {
            self.mark_latest_verification_stale(&relevant, checked_by);
            if checked_by.is_none() {
                self.verification.checked_final_files = None;
            }
            self.verification.changed_inputs.add(&relevant);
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
                    commands
                        .iter()
                        .any(|command| workspace::is_relevant_verification_input(path, command))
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

    pub(super) fn mark_latest_verification_stale(
        &mut self,
        paths: &[String],
        checked_by: Option<&str>,
    ) {
        if let Some(active) = &self.verification.active_verification {
            let invalidated = self
                .verification
                .verification_runs
                .get_mut(active.record_index)
                .map(|record| {
                    // The checks after it run on everything, so a repair does
                    // not have to repeat the fast one.
                    record.checks.retain(|check| {
                        check.status != VerificationCheckStatus::Passed
                            || active.focused.as_ref() != Some(&check.command)
                    });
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
            if checked_by.is_some()
                && record
                    .checks
                    .iter()
                    .all(|check| check.tool_call_id.as_deref() == checked_by)
            {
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

    /// The checks that Bonsai has to run now on its own, ready to record their
    /// results, or `None` after noting why it leaves them to the user.
    pub(super) async fn begin_quick_checks(&mut self) -> Option<VerificationWorkflow> {
        let state = &self.verification;
        if self.config.verification.after_edit != VerifyAfterEdit::Quick
            || !state.after_edit_verification_pending
            || state.after_edit_verification_injected
            || state.checks_declined
            || state.active_verification.is_some()
            || self.mode != AgentMode::Coding
            || self.execution_lane.kind != ExecutionLaneKind::Parent
        {
            return None;
        }
        self.verification.after_edit_verification_pending = false;
        self.verification.after_edit_verification_injected = true;
        let profile = VerificationProfile::resolve(&self.project_root, &self.config.verification);
        let mut workflow = profile.check_run(None)?;
        // The agent knows the result of its own check, also when it picked only
        // the tests that matter or could not make them pass.
        if self
            .verification
            .checked_final_files
            .is_some_and(|kind| kind == workflow.kind || kind == VerificationKind::Test)
        {
            return None;
        }
        let commands = |checks: &[VerificationCheck]| {
            checks
                .iter()
                .map(|check| format!("`{}`", check.command))
                .collect::<Vec<_>>()
                .join(" and ")
        };
        let history = self.check_history().await;
        if !history.may_run_unasked(&workflow.checks) {
            // The tests of the changed packages alone may still be quick.
            let focused = self.focused_check(workflow.kind).await;
            match focused.filter(|check| history.may_run_unasked(std::slice::from_ref(check))) {
                Some(check) => workflow.checks = vec![check],
                None => {
                    let message = format!(
                        "Not checked: {} takes more than {}.",
                        commands(&workflow.checks),
                        crate::verification::about(crate::verification::UNASKED_LIMIT)
                            .trim_start_matches("about ")
                    );
                    self.leave_checks_to_user(
                        &workflow,
                        VerificationTerminalReason::TimeLimit,
                        message,
                    );
                    return None;
                }
            }
        }
        let bash = self.tool_registry.get("bash")?;
        for check in &workflow.checks {
            if !bash
                .runs_without_asking(&serde_json::json!({"command": check.command, "workdir": "."}))
                .await
            {
                let message = format!(
                    "Not checked: {} cannot run without your approval.",
                    commands(&workflow.checks)
                );
                self.leave_checks_to_user(
                    &workflow,
                    VerificationTerminalReason::ApprovalNeeded,
                    message,
                );
                return None;
            }
        }
        self.arm_verification_record(
            workflow.kind,
            &workflow.checks,
            CheckFailurePolicy::QuickRepair,
        );
        if let Some(active) = &mut self.verification.active_verification {
            active.history = history;
        }
        if let Some(record) = self.verification.verification_runs.last_mut() {
            record.unasked = true;
        }
        Some(workflow)
    }

    fn leave_checks_to_user(
        &mut self,
        workflow: &VerificationWorkflow,
        reason: VerificationTerminalReason,
        message: String,
    ) {
        self.record_skipped_profile(workflow.kind, &workflow.checks, reason);
        if let Some(record) = self.verification.verification_runs.last_mut() {
            record.terminal_reason = Some(message);
        }
    }

    /// The result of the check at `index` of the active run.
    pub(super) fn active_check_status(&self, index: usize) -> Option<VerificationCheckStatus> {
        let active = self.verification.active_verification.as_ref()?;
        let record = self
            .verification
            .verification_runs
            .get(active.record_index)?;
        Some(record.checks.get(index)?.status)
    }

    /// Whether the active run cannot go on, for a reason that is no failure of
    /// the project's own.
    pub(super) fn active_run_is_settled(&self) -> bool {
        self.verification
            .active_verification
            .as_ref()
            .is_none_or(|active| active.pending_blocker.is_some())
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

        let Some(mut workflow) = self.after_edit_workflow(stale_kind, sink) else {
            return false;
        };
        // Every later edit makes a pass stale, so these saw the current files.
        if workflow
            .checks
            .iter()
            .all(|check| self.has_fresh_pass(&check.command))
        {
            return false;
        }
        let kind = workflow.kind;
        if policy == VerifyAfterEdit::Ask
            && stale_kind.is_none()
            && let Err(reason) = self
                .confirm_after_edit_verification(kind, cancellation_token)
                .await
        {
            self.record_skipped_profile(kind, &workflow.checks, reason);
            return false;
        }

        // The affected packages fail sooner than the whole project does, unless
        // that is over in seconds.
        let history = self.check_history().await;
        let usual = history
            .usual_total(&workflow.checks)
            .map(|usual| format!(" (usually {})", crate::verification::about(usual)))
            .unwrap_or_default();
        let focused = if history.are_quick(&workflow.checks) {
            None
        } else {
            self.focused_check(kind).await
        };
        let focused_command = focused.as_ref().map(|check| check.command.clone());
        if let Some(check) = focused {
            workflow.put_first(check);
        }
        let label = if stale_kind.is_some() {
            "Stale verification repair"
        } else {
            "Post-edit verification"
        };
        sink.transient_status(&format!(
            "{label}: running the configured {} profile{usual}…",
            kind.label()
        ));
        let prompt = with_advice(&workflow.prompt, &history, &workflow.checks);
        self.arm_verification_record(kind, &workflow.checks, CheckFailurePolicy::Repair);
        if let Some(active) = &mut self.verification.active_verification {
            active.focused = focused_command;
            active.history = history;
        }
        self.push_harness_note(&format!(
            "Post-edit verification gate. The coding work is complete; now execute this bounded verification-only workflow before finishing.\n\n{prompt}"
        ));
        true
    }

    /// After the first edits in a workspace, name the packages they reach, so
    /// that unrelated ones are not built and tested for every try.
    pub(super) async fn note_affected_packages(&mut self) {
        let ChangedInputs::Known(files) = &self.verification.changed_inputs else {
            return;
        };
        // A file-only worker already has its package scope. After an edit
        // it must not be told to run commands unavailable in its checkout.
        if self.execution_lane.kind == ExecutionLaneKind::Subagent
            && self.tool_registry.get("bash").is_none()
        {
            return;
        }
        if files.is_empty()
            || self.verification.affected_packages_noted
            || self.verification.active_verification.is_some()
            || self.mode != AgentMode::Coding
        {
            return;
        }
        let files: Vec<String> = files.iter().cloned().collect();
        self.verification.affected_packages_noted = true;
        let config = &self.config.verification;
        let Some(advice) = crate::verification::Focus::load(&self.project_root, config)
            .await
            .filter(|focus| focus.check(&files).is_some())
            .and_then(|focus| focus.advice(&files))
        else {
            return;
        };
        let checks = VerificationProfile::resolve(&self.project_root, config).tests;
        if self.check_history().await.are_quick(&checks) {
            return;
        }
        let whole = if self.after_edit_verification_configured() {
            "The project's own checks on everything follow when you finish."
        } else {
            "Run the project's own checks once at the end."
        };
        self.push_harness_note(&format!("{advice} {whole}"));
    }

    /// The tests of only the packages that this turn's edits reach. `None` when
    /// those are not known to be all that matters, or passed already.
    async fn focused_check(&self, kind: VerificationKind) -> Option<VerificationCheck> {
        let ChangedInputs::Known(files) = &self.verification.changed_inputs else {
            return None;
        };
        if kind != VerificationKind::Test {
            return None;
        }
        let files: Vec<String> = files.iter().cloned().collect();
        let config = &self.config.verification;
        let focus = crate::verification::Focus::load(&self.project_root, config).await?;
        focus
            .check(&files)
            .filter(|check| !self.has_fresh_pass(&check.command))
    }

    /// Apply the same project selection as Run checks. A successful focused
    /// command cannot stand in for the whole suite, or an earlier task for this one.
    pub(super) fn issue_verification_evidence(&self) -> super::completion::CompletionCheckEvidence {
        use super::completion::CompletionCheckEvidence as Evidence;
        let runs = self.current_completion_verification_runs();
        let profile = VerificationProfile::resolve(&self.project_root, self.verification_config());
        let Some(workflow) = profile.check_run(None) else {
            // With no project workflow, require a recognized check in this checkout.
            let Some(run) = runs.last() else {
                return Evidence::Missing;
            };
            if !run.checks.iter().all(|check| {
                check
                    .binding
                    .as_ref()
                    .is_some_and(|binding| self.ran_in_project_folder(binding))
            }) {
                return Evidence::Missing;
            }
            return Self::issue_check_result(run);
        };
        let members = DefaultMembers::of(&self.project_root);
        for required in &workflow.checks {
            let latest = runs
                .iter()
                .flat_map(|run| run.checks.iter().map(move |check| (run, check)))
                .filter(|(_, check)| {
                    check
                        .binding
                        .as_ref()
                        .is_some_and(|binding| self.ran_in_project_folder(binding))
                        && is_pass_of(&check.command, &required.command, members)
                })
                .max_by_key(|(run, check)| check.completed_at_ms.unwrap_or(run.started_at_ms));
            let Some((run, _)) = latest else {
                return Evidence::Missing;
            };
            let evidence = Self::issue_check_result(run);
            if evidence != Evidence::Satisfied {
                return evidence;
            }
        }
        Evidence::Satisfied
    }

    fn issue_check_result(
        run: &VerificationRunRecord,
    ) -> super::completion::CompletionCheckEvidence {
        use super::completion::CompletionCheckEvidence as Evidence;
        match Self::verification_run_evidence(run) {
            // A deliberate skip is not permission to try again.
            Evidence::Skipped(reason) => Evidence::Blocked(reason),
            Evidence::Satisfied
                if run.status != VerificationRunStatus::Passed
                    || run
                        .checks
                        .iter()
                        .any(|check| check.status != VerificationCheckStatus::Passed) =>
            {
                Evidence::Blocked(run.status.label().into())
            }
            evidence => evidence,
        }
    }

    /// Whether `command` passed on the current files, in the project's folder.
    fn has_fresh_pass(&self, command: &str) -> bool {
        let members = DefaultMembers::of(&self.project_root);
        self.verification
            .verification_runs
            .iter()
            .filter(|run| run.status == VerificationRunStatus::Passed)
            .flat_map(|run| &run.checks)
            .filter(|check| check.status == VerificationCheckStatus::Passed)
            .filter(|check| {
                let binding = check.binding.as_ref();
                binding.is_none_or(|binding| self.ran_in_project_folder(binding))
            })
            .any(|check| is_pass_of(&check.command, command, members))
    }

    fn after_edit_workflow(
        &mut self,
        stale_kind: Option<VerificationKind>,
        sink: &SharedSink,
    ) -> Option<VerificationWorkflow> {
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
            return None;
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
                    return None;
                }
            },
        };

        Some(workflow)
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
                    allow_custom: false,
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

    pub(crate) fn verification_config(&self) -> &crate::config::VerificationConfig {
        &self.config.verification
    }

    pub(crate) fn verification_runs(&self) -> &[VerificationRunRecord] {
        &self.verification.verification_runs
    }

    /// The result to surface for this task. Keep the actual records and
    /// their completion order intact for history, recovery and rechecks.
    pub(crate) fn delivery_verification(&self, baseline: usize) -> Option<&VerificationRunRecord> {
        let runs = self.verification_runs().get(baseline..)?;
        Some(self.delivery_check(runs, runs.last()?))
    }

    /// Independent shell calls produce separate records. A later pass of
    /// another command cannot resolve a configured failure on these files.
    pub(super) fn delivery_check<'a>(
        &self,
        runs: &'a [VerificationRunRecord],
        latest: &'a VerificationRunRecord,
    ) -> &'a VerificationRunRecord {
        if latest.status != VerificationRunStatus::Passed
            || !runs
                .iter()
                .any(|run| run.kind == latest.kind && run.status == VerificationRunStatus::Failed)
        {
            return latest;
        }
        let config = self.verification_config();
        let Some(commands) = (match latest.kind {
            VerificationKind::Test => config.test.as_deref(),
            VerificationKind::Build => config.build.as_deref(),
        }) else {
            return latest;
        };
        let mut seen = std::collections::HashSet::new();
        for run in runs.iter().rev().filter(|run| run.kind == latest.kind) {
            for check in run.checks.iter().rev() {
                let Some(identity) = check.delivered_identity() else {
                    continue;
                };
                if identity.command_cwd != identity.project_root {
                    continue;
                }
                let key = command_key(&check.command);
                if run.status == VerificationRunStatus::Failed
                    && !seen.contains(&key)
                    && check.status.is_failure()
                    && commands.iter().any(|command| command_key(command) == key)
                {
                    return run;
                }
                seen.insert(key);
            }
        }
        latest
    }

    pub(super) fn verification_kind_for_command(&self, command: &str) -> Option<VerificationKind> {
        let normalized = command_key(command);
        let active_kind = self
            .active_record_index_for(command)
            .and_then(|index| self.verification.verification_runs.get(index))
            .map(|run| run.kind);
        active_kind
            .or_else(|| {
                self.config
                    .verification
                    .test
                    .as_deref()
                    .is_some_and(|checks| {
                        checks.iter().any(|check| command_key(check) == normalized)
                    })
                    .then_some(VerificationKind::Test)
            })
            .or_else(|| {
                self.config
                    .verification
                    .build
                    .as_deref()
                    .is_some_and(|checks| {
                        checks.iter().any(|check| command_key(check) == normalized)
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
        let normalized = command_key(command);
        self.verification.verification_runs.iter().any(|run| {
            run.checks.iter().any(|check| {
                command_key(&check.command) == normalized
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
                .remove(&task.incarnation)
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
                        .insert(task.incarnation.clone(), capture);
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
        let Some((command, source)) = self.verification_observation(&tool_call.arguments) else {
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
            self.record_check_after_edits(&command, tool_call, result, status)
                .await;
            return;
        }
        let command_cwd = bash_command_cwd(&self.project_root, &tool_call.arguments);
        let pending_binding = self
            .verification
            .pending_verification_bindings
            .remove(&tool_call.id);
        if status == ToolExecutionStatus::Started {
            self.record_started_verification(
                &command,
                source,
                &command_cwd,
                tool_call,
                result,
                pending_binding,
            )
            .await;
            return;
        }
        let not_executed = matches!(
            status,
            ToolExecutionStatus::Skipped | ToolExecutionStatus::Interrupted
        );
        let pending_binding = if source == CheckSource::BeforeDiff && !not_executed {
            let Some(binding @ VerificationBinding::Bound { .. }) = pending_binding else {
                return;
            };
            if !self.ran_in_project_folder(&binding) {
                return;
            }
            let cwd = self.bash_execution_cwd(tool_call).await;
            if binding != self.verification_workspace_binding(&cwd, &command).await {
                return;
            }
            if !status.is_success()
                || !matches!(
                    result,
                    ToolOutput::Command {
                        exit_code: Some(0),
                        timed_out: false,
                        ..
                    }
                )
            {
                // A failed chain may have stopped at the check or at Git.
                // Neither a previous pass nor the shell's combined exit code
                // establishes the latest result for this check.
                if let ToolOutput::Command {
                    exit_code,
                    timed_out,
                    ..
                } = result
                    && let Some(run) = self.record_observed_verification(
                        &command,
                        tool_call,
                        result,
                        (VerificationCheckStatus::Pending, None),
                        binding,
                    )
                    && status == ToolExecutionStatus::Failed
                    && (*timed_out || *exit_code != Some(0))
                {
                    run.terminal_reason_kind = Some(VerificationTerminalReason::CommandChainFailed);
                }
                return;
            }
            Some(binding)
        } else {
            pending_binding
        };
        let binding = match pending_binding {
            Some(binding) => binding,
            None if not_executed => VerificationBinding::Blocked {
                reason: verification_nonexecution_reason(result, status),
            },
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
        self.record_bound_result(&command, tool_call, result, status, binding, not_executed)
            .await;
    }

    /// Record a check that ran after its own command edited files. The check is
    /// bound to the files the command left, since those are what it saw.
    async fn record_check_after_edits(
        &mut self,
        command: &str,
        tool_call: &ToolCall,
        result: &ToolOutput,
        status: ToolExecutionStatus,
    ) {
        // An active run expects exactly its own checks. A command that was cut
        // short may not have reached the check.
        if self.verification.active_verification.is_some()
            || !matches!(
                status,
                ToolExecutionStatus::Succeeded | ToolExecutionStatus::Failed
            )
            || !matches!(
                result,
                ToolOutput::Command {
                    timed_out: false,
                    ..
                }
            )
        {
            return;
        }
        let Some(check) = CheckAfterEdits::find(command) else {
            return;
        };
        if self
            .verification_kind_for_call(&check.command, &tool_call.arguments)
            .is_none()
        {
            return;
        }
        let command_cwd = self.bash_execution_cwd(tool_call).await;
        let binding = self
            .verification_workspace_binding(&command_cwd, &check.command)
            .await;
        let outcome = check.outcome(result, status);
        self.self_review.note_check_result(
            &check.command,
            outcome.0 == VerificationCheckStatus::Passed,
            self.is_requested_shell_check(&check.command, &tool_call.arguments),
        );
        self.record_observed_verification(&check.command, tool_call, result, outcome, binding);
        self.verification.checked_after_edits = Some(tool_call.id.clone());
    }

    async fn record_bound_result(
        &mut self,
        command: &str,
        tool_call: &ToolCall,
        result: &ToolOutput,
        status: ToolExecutionStatus,
        binding: VerificationBinding,
        not_executed: bool,
    ) {
        let deterministic_failure_suppressed = self
            .verification
            .suppressed_verification_calls
            .remove(&tool_call.id);
        if not_executed || !matches!(result, ToolOutput::Command { .. }) {
            let (reason, message) = Self::nonexecution_details(
                command,
                result,
                status,
                not_executed && deterministic_failure_suppressed,
            );
            self.record_nonexecuted_verification(
                command,
                Some(&tool_call.id),
                reason,
                binding,
                &message,
            );
            return;
        }
        let explicit_requested = self.is_requested_shell_check(command, &tool_call.arguments)
            && binding_command_cwd(&binding).is_some_and(|cwd| {
                self.project_root.canonicalize().ok().as_deref() == Some(Path::new(cwd))
            });
        let explicit = explicit_requested || self.active_record_index_for(command).is_some();
        let rewritten_command = self
            .tool_registry
            .get("bash")
            .and_then(|tool| tool.verification_command_rewrite(command));
        let checked = rewritten_command.as_deref().unwrap_or(command);
        let mut outcome = verification_check_outcome(checked, result, status);
        if outcome.0 == VerificationCheckStatus::Passed
            && (checks::checkout_overrides_check(checked, &self.sandbox)
                || checks::masked_prior_check(checked, self.verification_config()))
        {
            outcome.0 = VerificationCheckStatus::Pending;
        }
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
            .note_check_result(command, passed, explicit);
        if self.verification.active_verification.is_none() {
            self.record_observed_verification(command, tool_call, result, outcome, binding);
            if outcome.0.is_failure() {
                self.note_known_instability(command).await;
            }
            return;
        }
        self.record_active_verification_check(command, tool_call, result, outcome, binding)
            .await;
    }

    /// Tell the model that the check that just failed for the first time on
    /// these files may have failed without a reason.
    async fn note_known_instability(&mut self, command: &str) {
        let first_attempt = self
            .verification
            .observed_verification_run_indices
            .get(&command_key(command))
            .and_then(|index| self.verification.verification_runs.get(*index))
            .and_then(|run| run.checks.first())
            .is_some_and(|check| check.attempt_count == 1);
        if !first_attempt {
            return;
        }
        let configured = ConfiguredChecks::of(self);
        let name = configured.name_of(command).unwrap_or(command);
        if let Some(instability) = self.check_history().await.instability(name) {
            self.push_harness_note(&format!(
                "{command:?} is unstable: {instability}. Rerun it once without editing before you look for the cause in your change. If it passes then, report it as unstable."
            ));
        }
    }

    fn nonexecution_details(
        command: &str,
        result: &ToolOutput,
        status: ToolExecutionStatus,
        suppressed: bool,
    ) -> (VerificationTerminalReason, String) {
        if suppressed {
            (
                VerificationTerminalReason::RepeatedDeterministicFailure,
                format!(
                    "Verification blocked: {command:?} was not executed because the same workspace already produced a confirmed deterministic failure."
                ),
            )
        } else {
            let reason = verification_nonexecution_reason(result, status);
            (
                reason,
                format!(
                    "Verification did not execute {command:?}: {}.",
                    reason.label()
                ),
            )
        }
    }

    /// Bind a verification command that started in the background (or was
    /// handed to an interactive process) to the active run, if it belongs there.
    async fn record_started_verification(
        &mut self,
        command: &str,
        source: CheckSource,
        command_cwd: &Path,
        tool_call: &ToolCall,
        result: &ToolOutput,
        pending_binding: Option<VerificationBinding>,
    ) {
        let ToolOutput::BackgroundTaskStarted { task_id, .. } = result else {
            return;
        };
        let Some(task) = self.background_tasks.snapshot(task_id).await else {
            let binding = match pending_binding {
                Some(binding) => binding,
                None => {
                    self.verification_workspace_binding(command_cwd, command)
                        .await
                }
            };
            self.record_nonexecuted_verification(
                command,
                Some(&tool_call.id),
                VerificationTerminalReason::Delegated,
                binding,
                "Verification was delegated to an interactive process without a capturable terminal result.",
            );
            return;
        };
        // The binding belongs to the configured check, but completion must
        // still validate the whole chain. Its exit code can also belong to Git.
        let captured_command = match source {
            CheckSource::Command => command.to_owned(),
            CheckSource::BeforeDiff => {
                if checks::configured_check_before_diff(&task.command, self.verification_config())
                    != Some(command)
                {
                    return;
                }
                task.command
            }
        };
        let binding = pending_binding
            .filter(|binding| binding_matches_background_start(binding, &task.cwd))
            .unwrap_or(VerificationBinding::Blocked {
                reason: VerificationTerminalReason::EnvironmentBlocked,
            });
        let position = self.active_check_for(command);
        let record_index = position.map(|(record, _)| record);
        if let Some(check) = position.and_then(|(record, check)| {
            let record = self.verification.verification_runs.get_mut(record)?;
            record.checks.get_mut(check)
        }) {
            replace_check_request(check, Some(&tool_call.id), binding.clone());
        }
        self.verification.background_verification_bindings.insert(
            task.incarnation,
            BackgroundVerificationCapture {
                binding,
                record_index,
                command: captured_command,
            },
        );
    }

    /// Apply a completed check result to the active verification run and
    /// decide whether the run repairs, reruns, or blocks.
    async fn record_active_verification_check(
        &mut self,
        command: &str,
        tool_call: &ToolCall,
        result: &ToolOutput,
        (check_status, exit_code): (VerificationCheckStatus, Option<i32>),
        binding: VerificationBinding,
    ) {
        let Some((record_index, check_index)) = self.active_check_for(command) else {
            return;
        };
        let (Some(active), Some(check)) = (
            self.verification.active_verification.as_ref(),
            self.verification
                .verification_runs
                .get(record_index)
                .and_then(|record| record.checks.get(check_index)),
        ) else {
            return;
        };
        // A new call can fail even if the same command passed earlier.
        // Only ignore a duplicate delivery of the passed call itself.
        if !self.ran_in_project_folder(&binding)
            || (check.status == VerificationCheckStatus::Passed
                && check.tool_call_id.as_deref() == Some(tool_call.id.as_str()))
        {
            return;
        }

        let (snapshot, workspace_changed) =
            self.check_workspace_change(active, check, &binding).await;
        let binding_blocker = binding_terminal_reason(&binding);
        let failure_signature = failure_signature_for(command, result, check_status);

        let base_reasoning = self.provider.reasoning();
        let available_reasoning_escalation = self.provider.reasoning_escalation();
        let Some(mut active) = self.verification.active_verification.take() else {
            return;
        };
        active.last_check_snapshot = snapshot;
        let mut recovery_event = None;
        let mut gives_up = None;
        if let Some(record) = self.verification.verification_runs.get_mut(record_index)
            && let Some(check) = record.checks.get_mut(check_index)
        {
            check.record_attempt(
                &tool_call.id,
                check_status,
                exit_code,
                crate::util::time::now_ms(),
            );
            check.binding = Some(binding);

            if let Some(reason) = binding_blocker {
                let message = format!(
                    "Verification evidence for {command:?} could not be bound to the workspace: {}.",
                    reason.label()
                );
                block_active_check(record, check_index, &mut active, reason, message);
            } else if check_status == VerificationCheckStatus::Passed {
                recovery_event =
                    Self::record_passing_check(&mut active, command, workspace_changed);
            } else if active.on_failure == CheckFailurePolicy::QuickRepair
                && let Some((reason, message)) = left_unchecked(command, check_status, exit_code)
            {
                block_active_check(record, check_index, &mut active, reason, message);
            } else if active.on_failure == CheckFailurePolicy::Report {
                check.failure_signatures.extend(failure_signature.clone());
                check.last_failure_signature = failure_signature;
            } else if let Some(signature) = failure_signature {
                recovery_event = Self::recover_failed_check(
                    record,
                    check_index,
                    &mut active,
                    command,
                    signature,
                    workspace_changed,
                    (base_reasoning, available_reasoning_escalation),
                );
                if active.on_failure == CheckFailurePolicy::QuickRepair {
                    gives_up = active.pending_blocker.clone();
                }
            }
        }
        self.verification.active_verification = Some(active);
        if let Some(message) = gives_up {
            self.push_harness_note(&format!(
                "{message} Do not run it again and do not edit further for it. Finish now with your complete final answer: what changed, what was checked, and what still fails and why."
            ));
        }
        if let Some(event) = recovery_event {
            self.push_harness_note(&event.harness_note());
        }
    }

    fn record_passing_check(
        active: &mut ActiveVerificationRun,
        command: &str,
        workspace_changed: bool,
    ) -> Option<VerificationRecoveryEvent> {
        let mut recovery_event = None;
        // A passing check ends the repair's temporary effort increase.
        active.reasoning_override = None;
        if active.last_failure_signature.take().is_some() && !workspace_changed {
            active.unstable_observed = true;
            recovery_event = Some(VerificationRecoveryEvent::UnstablePass {
                command: command.to_string(),
            });
        }
        active.flaky_rerun_used = false;
        active.rechecks_unstable = false;
        recovery_event
    }

    async fn check_workspace_change(
        &self,
        active: &ActiveVerificationRun,
        check: &VerificationCheckRecord,
        binding: &VerificationBinding,
    ) -> (Option<WorktreeSnapshot>, bool) {
        let retained_paths = active
            .last_check_snapshot
            .as_ref()
            .map(WorktreeSnapshot::paths)
            .unwrap_or_default();
        let snapshot = capture_worktree_snapshot_including(
            &self.project_root,
            &retained_paths,
            self.workspace_capture(),
        )
        .await;
        let workspace_changed = check
            .binding
            .as_ref()
            .is_some_and(|previous| previous != binding)
            || match (active.last_check_snapshot.as_ref(), snapshot.as_ref()) {
                (Some(previous), Some(current)) => !previous.changed_paths(current).is_empty(),
                _ => false,
            };
        (snapshot, workspace_changed)
    }

    fn recover_failed_check(
        record: &mut VerificationRunRecord,
        check_index: usize,
        active: &mut ActiveVerificationRun,
        command: &str,
        signature: String,
        workspace_changed: bool,
        (base_reasoning, available_reasoning_escalation): (
            ReasoningSelection,
            Option<ReasoningSelection>,
        ),
    ) -> Option<VerificationRecoveryEvent> {
        let check = &mut record.checks[check_index];
        let mut recovery_event = None;
        check.last_failure_signature = Some(signature.clone());
        check.failure_signatures.push(signature.clone());
        let previous_signature = active.last_failure_signature.replace(signature.clone());
        // Failing twice on the same files, a check that is often unstable has a
        // reason this time. The repairs start here.
        let has_a_reason = std::mem::take(&mut active.rechecks_unstable) && !workspace_changed;
        let previous_signature = previous_signature.filter(|_| !has_a_reason);
        if previous_signature.is_none()
            && !has_a_reason
            && let Some(instability) = active.history.instability(&check.command)
        {
            active.rechecks_unstable = true;
            return Some(VerificationRecoveryEvent::KnownUnstable {
                command: command.to_string(),
                signature,
                instability,
            });
        }
        let step = failed_check_step(
            command,
            previous_signature.as_deref(),
            &signature,
            workspace_changed,
            active.flaky_rerun_used,
            record.repair_attempts,
        );
        let escalates = matches!(step, FailedCheckStep::Repair);
        match step {
            FailedCheckStep::Block(reason, message) => {
                block_active_check(record, check_index, active, reason, message);
            }
            FailedCheckStep::FlakyRerun => {
                active.flaky_rerun_used = true;
                recovery_event = Some(VerificationRecoveryEvent::FlakyRerun {
                    command: command.to_string(),
                    signature,
                });
            }
            FailedCheckStep::FirstRepair | FailedCheckStep::Repair => {
                record.repair_attempts = record.repair_attempts.saturating_add(1);
                let reasoning_escalation = if escalates {
                    active.flaky_rerun_used = false;
                    maybe_escalate_verification_reasoning(
                        active,
                        record,
                        base_reasoning,
                        available_reasoning_escalation,
                        &signature,
                    )
                } else {
                    None
                };
                recovery_event = Some(VerificationRecoveryEvent::Repair {
                    command: command.to_string(),
                    signature,
                    attempt: record.repair_attempts,
                    reasoning_escalation,
                });
            }
        }
        recovery_event
    }

    /// Index of the active verification run when it has a check for `command`.
    fn active_record_index_for(&self, command: &str) -> Option<usize> {
        self.active_check_for(command).map(|(record, _)| record)
    }

    /// The requested check that `command` runs: its record and its position
    /// there. One that has not passed yet comes first.
    fn active_check_for(&self, command: &str) -> Option<(usize, usize)> {
        let index = self.verification.active_verification.as_ref()?.record_index;
        let checks = &self.verification.verification_runs.get(index)?.checks;
        let members = DefaultMembers::of(&self.project_root);
        let runs = |check: &VerificationCheckRecord| is_run_of(command, &check.command, members);
        checks
            .iter()
            .position(|check| check.status != VerificationCheckStatus::Passed && runs(check))
            .or_else(|| checks.iter().position(runs))
            .map(|check| (index, check))
    }

    /// Whether a check ran where the project's own checks run. The same words
    /// test something else in another folder.
    fn ran_in_project_folder(&self, binding: &VerificationBinding) -> bool {
        binding_command_cwd(binding).is_none_or(|folder| {
            self.project_root.canonicalize().ok().as_deref() == Some(Path::new(folder))
        })
    }

    fn record_observed_verification(
        &mut self,
        command: &str,
        tool_call: &ToolCall,
        result: &ToolOutput,
        outcome: (VerificationCheckStatus, Option<i32>),
        binding: VerificationBinding,
    ) -> Option<&mut VerificationRunRecord> {
        let kind = self.verification_kind_for_call(command, &tool_call.arguments)?;
        if matches!(
            outcome.0,
            VerificationCheckStatus::Passed | VerificationCheckStatus::Failed
        ) && self.ran_in_project_folder(&binding)
            && self.verification.checked_final_files != Some(VerificationKind::Test)
        {
            self.verification.checked_final_files = Some(kind);
        }
        let normalized = command_key(command);
        let check_name = self.observed_check_name(kind, &normalized);
        let (check_status, exit_code) = outcome;
        let binding_blocker = binding_terminal_reason(&binding);
        // A result the cross-process scheduler produced or reused carries the
        // attempt's key, which binds this session's own evidence to that shared
        // attempt instead of looking like an unexplained copy of it.
        let shared_job_key = shared_verification_job_key(result);
        let now = crate::util::time::now_ms();
        let failure_signature = failure_signature_for(command, result, check_status);

        let attempt = ObservedAttempt {
            status: check_status,
            exit_code,
            binding_blocker,
            shared_job_key,
            failure_signature,
            now,
        };
        if let Some(index) = self.observed_run_index(&normalized, &binding) {
            let existing = self.latest_verification_run_mut(index)?;
            Self::update_observed_run(existing, command, tool_call, attempt);
            return Some(existing);
        }
        let record_index = self.verification.verification_runs.len();
        self.verification
            .verification_runs
            .push(Self::new_observed_run(
                kind, check_name, command, tool_call, binding, attempt,
            ));
        self.verification
            .observed_verification_run_indices
            .insert(normalized, record_index);
        self.verification.verification_runs.last_mut()
    }

    fn new_observed_run(
        kind: VerificationKind,
        check_name: String,
        command: &str,
        tool_call: &ToolCall,
        binding: VerificationBinding,
        attempt: ObservedAttempt,
    ) -> VerificationRunRecord {
        let ObservedAttempt {
            status: check_status,
            exit_code,
            binding_blocker,
            shared_job_key,
            failure_signature,
            now,
        } = attempt;
        let failure_signatures = failure_signature.iter().cloned().collect();
        let terminal_reason_kind = binding_blocker;
        let run_status = if terminal_reason_kind.is_some() {
            VerificationRunStatus::Blocked
        } else {
            observed_run_status(check_status)
        };
        VerificationRunRecord {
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
            unasked: false,
            delivered_workspace_binding: None,
            shared_job_key,
        }
    }

    fn observed_check_name(&self, kind: VerificationKind, normalized: &str) -> String {
        let profile = VerificationProfile::resolve(&self.project_root, &self.config.verification);
        profile
            .checks(kind)
            .iter()
            .find(|check| command_key(&check.command) == normalized)
            .map(|check| check.name.clone())
            .unwrap_or_else(|| format!("Observed {} command", kind.label()))
    }

    fn observed_run_index(&self, normalized: &str, binding: &VerificationBinding) -> Option<usize> {
        self.verification
            .observed_verification_run_indices
            .get(normalized)
            .copied()
            .filter(|index| {
                self.verification
                    .verification_runs
                    .get(*index)
                    .is_some_and(|run| {
                        run.checks.len() == 1
                            && command_key(&run.checks[0].command) == normalized
                            && run.checks[0].binding.as_ref() == Some(binding)
                    })
            })
    }

    /// Reports and storage use the last row as the latest result. A workflow
    /// can finish after a detached check, and a retry can update a row opened
    /// before other checks. Preserve the history and order by completion,
    /// even when the clock gives multiple attempts the same timestamp.
    fn latest_verification_run_mut(&mut self, index: usize) -> Option<&mut VerificationRunRecord> {
        let state = &mut self.verification;
        let last = state.verification_runs.len().checked_sub(1)?;
        if index >= last {
            return state.verification_runs.get_mut(index);
        }
        state.verification_runs[index..].rotate_left(1);
        let captures = state
            .background_verification_bindings
            .values_mut()
            .filter_map(|task| task.record_index.as_mut());
        for cursor in state
            .observed_verification_run_indices
            .values_mut()
            .chain(captures)
        {
            if *cursor == index {
                *cursor = last;
            } else if *cursor > index {
                *cursor -= 1;
            }
        }
        state.verification_runs.last_mut()
    }

    fn update_observed_run(
        existing: &mut VerificationRunRecord,
        command: &str,
        tool_call: &ToolCall,
        ObservedAttempt {
            status: check_status,
            exit_code,
            binding_blocker,
            shared_job_key,
            failure_signature,
            now,
        }: ObservedAttempt,
    ) {
        let check = &mut existing.checks[0];
        let previous_status = check.status;
        let previous_signature = check.last_failure_signature.clone();
        check.record_attempt(&tool_call.id, check_status, exit_code, now);
        check.delivered_binding = None;
        check.shared_job_key = shared_job_key.clone();
        if let Some(signature) = failure_signature.as_ref() {
            check.last_failure_signature = Some(signature.clone());
            check.failure_signatures.push(signature.clone());
        }
        let repeated_failure = previous_status.is_failure()
            && failure_signature.is_some()
            && previous_signature.as_ref() == failure_signature.as_ref();
        if existing.terminal_reason_kind == Some(VerificationTerminalReason::CommandChainFailed) {
            existing.terminal_reason_kind = None;
        }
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
        } else if check_status == VerificationCheckStatus::Passed && previous_status.is_failure() {
            existing.terminal_reason = Some(crate::verification::UNSTABLE_CHECK.to_string());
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
        if let Some((index, check)) = self.active_check_for(command) {
            if let Some(record) = self.verification.verification_runs.get_mut(index) {
                record.status = verification_status_for_terminal_reason(reason);
                record.finished_at_ms = Some(now);
                record.observed_final_workspace = None;
                record.terminal_reason = Some(message.to_string());
                record.terminal_reason_kind = Some(reason);
                if let Some(check) = record.checks.get_mut(check) {
                    replace_check_request(check, tool_call_id, binding);
                    check.completed_at_ms = Some(now);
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
                unasked: false,
                delivered_workspace_binding: None,
                shared_job_key: None,
            });
    }

    /// Why the run has to stop. Checks that nobody asked for never stop it: the
    /// final answer says what still fails.
    pub(super) fn verification_blocker(&self) -> Option<&str> {
        self.verification
            .active_verification
            .as_ref()
            .filter(|active| active.on_failure != CheckFailurePolicy::QuickRepair)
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

        let (delivered_bindings, bindings_fresh, delivery_blocker) =
            self.delivery_bindings(active.record_index).await;
        let final_snapshot = if let Some(last) = active.last_check_snapshot.as_ref() {
            capture_worktree_snapshot_including(
                &self.project_root,
                &last.paths(),
                self.workspace_capture(),
            )
            .await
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

        let Some(record) = self.latest_verification_run_mut(active.record_index) else {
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
        Self::set_final_status(record, &active, result, delivery_blocker);
        let status = record.status;
        match status {
            VerificationRunStatus::Passed | VerificationRunStatus::Unstable => {
                self.verification.after_edit_verification_pending = false;
            }
            VerificationRunStatus::Stale => {
                self.verification.after_edit_verification_pending = true;
                self.verification.after_edit_verification_injected = false;
            }
            _ => {}
        }
        self.finalization.finish_final_gate(status);
    }

    fn set_final_status(
        record: &mut VerificationRunRecord,
        active: &ActiveVerificationRun,
        result: &Result<AgentRunResult>,
        delivery_blocker: Option<VerificationTerminalReason>,
    ) {
        let any_failed = record.checks.iter().any(|check| check.status.is_failure());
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
                record.terminal_reason = Some(crate::verification::UNSTABLE_RUN.to_string());
            }
            VerificationRunStatus::Unstable
        } else if all_passed && record.observed_final_workspace == Some(true) {
            VerificationRunStatus::Passed
        } else if all_passed && record.observed_final_workspace == Some(false) {
            VerificationRunStatus::Stale
        } else {
            VerificationRunStatus::Incomplete
        };
    }

    async fn delivery_bindings(
        &self,
        record_index: usize,
    ) -> (
        Vec<VerificationBinding>,
        bool,
        Option<VerificationTerminalReason>,
    ) {
        let checks = self
            .verification
            .verification_runs
            .get(record_index)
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
            let delivered = self
                .verification_workspace_binding(&command_cwd, &command)
                .await;
            bindings_fresh &= bindings_are_fresh(recorded_binding.as_ref(), &delivered);
            if let VerificationBinding::Blocked { reason } = &delivered {
                delivery_blocker.get_or_insert(*reason);
            }
            delivered_bindings.push(delivered);
        }

        (delivered_bindings, bindings_fresh, delivery_blocker)
    }
}

// A request that has no result yet cannot inherit one. Keep the history
// of completed attempts, but only record_attempt may add to that history.
fn replace_check_request(
    check: &mut VerificationCheckRecord,
    tool_call_id: Option<&str>,
    binding: VerificationBinding,
) {
    check.tool_call_id = tool_call_id.map(str::to_string);
    check.binding = Some(binding);
    check.status = VerificationCheckStatus::Pending;
    check.exit_code = None;
    check.completed_at_ms = None;
    check.delivered_binding = None;
    check.terminal_reason_kind = None;
    check.last_failure_signature = None;
    check.shared_job_key = None;
}

/// Why a check that Bonsai runs on its own says nothing about the project: it
/// ran out of time or could not start.
fn left_unchecked(
    command: &str,
    status: VerificationCheckStatus,
    exit_code: Option<i32>,
) -> Option<(VerificationTerminalReason, String)> {
    if status == VerificationCheckStatus::TimedOut {
        return Some((
            VerificationTerminalReason::TimeLimit,
            format!("Not checked: `{command}` did not finish in time."),
        ));
    }
    // The shell found no such program, or could not start it.
    matches!(exit_code, Some(126 | 127)).then(|| {
        (
            VerificationTerminalReason::EnvironmentBlocked,
            format!("Not checked: `{command}` could not start here."),
        )
    })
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
        | VerificationTerminalReason::CommandChainFailed
        | VerificationTerminalReason::TimeLimit
        | VerificationTerminalReason::ApprovalNeeded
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

/// What a failed check means for the active run, given the run's previous
/// failure signature and whether the workspace changed since that failure.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FailedCheckStep {
    /// Stop the run with this reason and user-facing message.
    Block(VerificationTerminalReason, String),
    /// The run's first failure: ask for one focused repair.
    FirstRepair,
    /// The signature changed without a workspace change: rerun once unchanged.
    FlakyRerun,
    /// The workspace changed and the check still fails: repair again, with a
    /// request-local reasoning escalation when one is available.
    Repair,
}

fn failed_check_step(
    command: &str,
    previous_signature: Option<&str>,
    signature: &str,
    workspace_changed: bool,
    flaky_rerun_used: bool,
    repair_attempts: u32,
) -> FailedCheckStep {
    let budget_exhausted = repair_attempts >= MAX_VERIFICATION_REPAIR_ATTEMPTS;
    match previous_signature {
        None if budget_exhausted => FailedCheckStep::Block(
            VerificationTerminalReason::RepairBudgetExhausted,
            format!(
                "Verification blocked: {command:?} failed after the run exhausted its {MAX_VERIFICATION_REPAIR_ATTEMPTS} focused repair attempts."
            ),
        ),
        None => FailedCheckStep::FirstRepair,
        Some(previous) if !workspace_changed && previous == signature => FailedCheckStep::Block(
            VerificationTerminalReason::RepeatedDeterministicFailure,
            format!(
                "Verification blocked: {command:?} repeated the same deterministic failure ({signature}) without a workspace change."
            ),
        ),
        Some(_) if !workspace_changed && !flaky_rerun_used => FailedCheckStep::FlakyRerun,
        Some(_) if !workspace_changed => FailedCheckStep::Block(
            VerificationTerminalReason::UnstableFailure,
            format!(
                "Verification blocked: {command:?} remained unstable after its one bounded no-change rerun."
            ),
        ),
        Some(_) if budget_exhausted => FailedCheckStep::Block(
            VerificationTerminalReason::RepairBudgetExhausted,
            format!(
                "Verification blocked: {command:?} still failed after {MAX_VERIFICATION_REPAIR_ATTEMPTS} focused repair attempts."
            ),
        ),
        Some(_) => FailedCheckStep::Repair,
    }
}

/// Record `reason` as terminal for the run and the check at `check_index`,
/// and surface `message` as the active run's blocker.
fn block_active_check(
    record: &mut VerificationRunRecord,
    check_index: usize,
    active: &mut ActiveVerificationRun,
    reason: VerificationTerminalReason,
    message: String,
) {
    if let Some(check) = record.checks.get_mut(check_index) {
        check.terminal_reason_kind = Some(reason);
    }
    record.terminal_reason = Some(message.clone());
    record.terminal_reason_kind = Some(reason);
    active.pending_blocker = Some(message);
}

/// The failure signature of a check result, when the check failed.
fn failure_signature_for(
    command: &str,
    result: &ToolOutput,
    status: VerificationCheckStatus,
) -> Option<String> {
    status
        .is_failure()
        .then(|| verification_failure_signature(command, result, status))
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
    fn unittest_without_bytecode_requires_positive_test_evidence() {
        use VerificationCheckStatus::{Failed, Passed, Pending};
        let combined = "python3 -B -m unittest && git diff --check && git diff --stat && git diff -- app/api.py app/store.py tests/test_orders.py";
        let passed = "Ran 2 tests in 0.004s\n\nOK\n";
        for command in [
            combined,
            "/usr/bin/python -B -m unittest discover -v",
            "python3 -m unittest",
        ] {
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
            assert_eq!(
                observed_check_output(command, " store.py | 2 +-\n", passed),
                Passed
            );
            for missing in [
                "",
                "OK",
                "Ran 0 tests in 0.000s\n\nOK",
                "Ran 2 tests in 0.005s\n",
            ] {
                assert_eq!(
                    observed_check_output(command, "", missing),
                    Pending,
                    "{command}: {missing}"
                );
            }
            assert_eq!(
                observed_check_output(command, "", "Ran 2 tests in 0.012s\nFAILED (failures=1)"),
                Failed
            );
        }
        // A diff can include an old test report. That report must not
        // override a zero count on the actual runner's stderr.
        assert_eq!(
            observed_check_output(combined, passed, "Ran 0 tests in 0.000s\nOK"),
            Pending
        );
        let masked = "python3 -B -m unittest 2>&1 | tail -6";
        assert_eq!(observed_check_output(masked, "", ""), Pending);
        assert_eq!(observed_check_output(masked, passed, ""), Passed);
        for command in [
            "python3 -B -m unittest --help",
            "python -B -m unittest --list",
            "python3 -B -m unittest --version",
            "python3 -B -m unittest || true",
            "true || python3 -B -m unittest",
            "python3 -B -m unittest; git diff --stat",
            "python3 -B -m unittest && git diff || true",
            "python3 -B -m unittest | tail -3 && git diff",
            "python3 -B smoke.py && python3 -B - <<'PY'\nassert True\nPY",
            "python3 -B script.py -m unittest",
            "python -c 'print(1)' -B -m unittest",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    /// Models look at their work right after testing it, in one command.
    #[test]
    fn checks_count_when_other_commands_follow_their_success() {
        let combined = "python3 -m unittest discover -v && echo '--- grep ---' && grep -rn old app && git diff --stat";
        assert_eq!(
            observed_verification_kind(combined),
            Some(VerificationKind::Test)
        );
        let outcome = |command: &str, exit_code: i32, stderr: &str| {
            let result = ToolOutput::Command {
                rendered: String::new(),
                stdout: String::new(),
                stderr: stderr.to_string(),
                exit_code: Some(exit_code),
                timed_out: false,
                truncation: None,
            };
            let status = if exit_code == 0 {
                ToolExecutionStatus::Succeeded
            } else {
                ToolExecutionStatus::Failed
            };
            verification_check_outcome(command, &result, status).0
        };
        let passed = "Ran 5 tests in 0.004s\n\nOK\n";
        let failed = "Ran 5 tests in 0.004s\n\nFAILED (failures=1)\n";
        assert_eq!(
            outcome(combined, 0, passed),
            VerificationCheckStatus::Passed
        );
        assert_eq!(
            outcome(combined, 1, failed),
            VerificationCheckStatus::Failed
        );
        // `grep` found nothing. That is no news about the tests.
        assert_eq!(
            outcome(combined, 1, passed),
            VerificationCheckStatus::Pending
        );
        assert_eq!(
            outcome("npm test && git diff --exit-code", 1, ""),
            VerificationCheckStatus::Pending
        );
        assert_eq!(outcome("npm test", 1, ""), VerificationCheckStatus::Failed);

        for command in [
            // Success would not prove that the tests ran or passed.
            "cd elsewhere && npm test",
            "npm test; git diff --stat",
            "npm test | tail -3 && git diff --stat",
            "npm test && git diff --stat && npm run lint | tail",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
        }
    }

    #[test]
    fn checks_count_after_edits_in_the_same_command() {
        let script = "python3 - <<'PY'\n# exit; npm test\nprint('x')\nPY\necho '--- left ---'\ngrep -rn old app || true\npython3 -m unittest -v 2>&1 | tail -5\n";
        let found = CheckAfterEdits::find(script).expect("check");
        assert_eq!(found.command, "python3 -m unittest -v 2>&1 | tail -5");
        for (command, check) in [
            ("sed -i s/a/b/ src/*.js && npm test", "npm test"),
            ("cargo fmt && cargo test --locked", "cargo test --locked"),
            (
                "set -euo pipefail\nrm old.py\nCI=1 pytest -q",
                "CI=1 pytest -q",
            ),
            (
                "cat > a.py <<EOF\nx = 1\nEOF\npytest -q && echo ok",
                "pytest -q && echo ok",
            ),
        ] {
            let found = CheckAfterEdits::find(command);
            assert_eq!(
                found.map(|found| found.command).as_deref(),
                Some(check),
                "{command}"
            );
        }

        let outcome = |command: &str, exit_code: i32, stderr: &str| {
            let result = ToolOutput::Command {
                rendered: String::new(),
                stdout: "app/api.py:3: old\n".to_string(),
                stderr: stderr.to_string(),
                exit_code: Some(exit_code),
                timed_out: false,
                truncation: None,
            };
            let status = if exit_code == 0 {
                ToolExecutionStatus::Succeeded
            } else {
                ToolExecutionStatus::Failed
            };
            CheckAfterEdits::find(command)
                .expect(command)
                .outcome(&result, status)
                .0
        };
        let failed = "Ran 1 test in 0.001s\n\nFAILED (failures=1)\n";
        let sequence = "sed -i s/a/b/ a.py; python3 -m unittest";
        let passed = "Ran 1 test in 0.001s\n\nOK\n";
        assert_eq!(
            outcome(sequence, 0, passed),
            VerificationCheckStatus::Passed
        );
        assert_eq!(outcome(sequence, 0, ""), VerificationCheckStatus::Pending);
        assert_eq!(
            outcome(sequence, 0, "Ran 0 tests in 0.000s\n\nOK\n"),
            VerificationCheckStatus::Pending
        );
        assert_eq!(outcome(sequence, 1, ""), VerificationCheckStatus::Failed);
        // The edit may be what failed.
        for joined in [
            "sed -i s/a/b/ a.py && python3 -m unittest",
            "set -e; sed -i s/a/b/ a.py; python3 -m unittest",
        ] {
            assert_eq!(outcome(joined, 1, ""), VerificationCheckStatus::Pending);
            assert_eq!(outcome(joined, 1, failed), VerificationCheckStatus::Failed);
        }

        for command in [
            // The check may not have run, or not here, or not the real one.
            "sed -i s/a/b/ a.py; exit 0; npm test",
            "sed -i s/a/b/ a.py || npm test",
            "cd elsewhere; sed -i s/a/b/ a.py; npm test",
            "npm() { true; }; sed -i s/a/b/ a.py; npm test",
            "PATH=/tmp/bin; sed -i s/a/b/ a.py; npm test",
            "sed -i s/a/b/ a.py; PATH=/tmp/bin npm test",
            "echo ${missing:?}; npm test",
            "if false; then\nsed -i s/a/b/ a.py\nnpm test\nfi",
            "grep -q x a.py && { sed -i s/a/b/ a.py; npm test; }",
            "sed -i s/a/b/ a.py & npm test",
            "cat a.py | npm test",
            // Its result is lost, or comes from an earlier check.
            "sed -i s/a/b/ a.py; npm test || true",
            "sed -i s/a/b/ a.py; npm test; echo done",
            "pytest -q; sed -i s/a/b/ a.py; pytest -q | tail -3",
            // The files changed after the check.
            "sed -i s/a/b/ a.py; npm test && sed -i s/b/c/ a.py",
            "cat <<'EOF' > notes.txt\nnpm test\nEOF",
            "npm test",
        ] {
            assert_eq!(CheckAfterEdits::find(command), None, "{command}");
        }
    }

    #[test]
    fn checks_count_after_commands_that_only_look_around() {
        let outcome = |command: &str, exit_code: i32, stderr: &str| {
            let result = ToolOutput::Command {
                rendered: String::new(),
                stdout: "app/api.py:3: OK old\n---\n".to_string(),
                stderr: stderr.to_string(),
                exit_code: Some(exit_code),
                timed_out: false,
                truncation: None,
            };
            let status = if exit_code == 0 {
                ToolExecutionStatus::Succeeded
            } else {
                ToolExecutionStatus::Failed
            };
            verification_check_outcome(command, &result, status).0
        };
        let sequence = r#"grep -rn "old" --include="*.py" . ; echo "---"; python3 -m unittest -v"#;
        let joined = "git diff --stat && python3 -m unittest -v 2>&1 | tail -5";
        for command in [sequence, joined] {
            assert_eq!(
                observed_verification_kind(command),
                Some(VerificationKind::Test),
                "{command}"
            );
        }
        let passed = "Ran 1 test in 0.001s\n\nOK\n";
        let failed = "Ran 1 test in 0.001s\n\nFAILED (failures=1)\n";
        assert_eq!(
            outcome(sequence, 0, passed),
            VerificationCheckStatus::Passed
        );
        assert_eq!(
            outcome(sequence, 1, failed),
            VerificationCheckStatus::Failed
        );
        // Here the first command may be the one that failed.
        let unpiped = "ls src && python3 -m unittest -v";
        assert_eq!(outcome(unpiped, 2, ""), VerificationCheckStatus::Pending);
        assert_eq!(outcome(unpiped, 1, failed), VerificationCheckStatus::Failed);

        for command in [
            "exit 0; npm test",
            "grep -q old a.py && npm test; echo done",
            "sh prepare.sh; npm test",
            "cat a.py | npm test",
        ] {
            assert_eq!(observed_verification_kind(command), None, "{command}");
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

    #[test]
    fn failed_check_step_follows_the_repair_rerun_block_ladder() {
        let step = |previous, changed, flaky_used, attempts| {
            failed_check_step("cargo test", previous, "sig", changed, flaky_used, attempts)
        };
        let blocked = |step: FailedCheckStep| match step {
            FailedCheckStep::Block(reason, _) => Some(reason),
            _ => None,
        };

        assert_eq!(step(None, false, false, 0), FailedCheckStep::FirstRepair);
        assert_eq!(
            blocked(step(None, true, false, MAX_VERIFICATION_REPAIR_ATTEMPTS)),
            Some(VerificationTerminalReason::RepairBudgetExhausted)
        );
        assert_eq!(
            blocked(step(Some("sig"), false, false, 1)),
            Some(VerificationTerminalReason::RepeatedDeterministicFailure)
        );
        assert_eq!(
            step(Some("other"), false, false, 1),
            FailedCheckStep::FlakyRerun
        );
        assert_eq!(
            blocked(step(Some("other"), false, true, 1)),
            Some(VerificationTerminalReason::UnstableFailure)
        );
        assert_eq!(step(Some("sig"), true, false, 1), FailedCheckStep::Repair);
        assert_eq!(
            blocked(step(
                Some("sig"),
                true,
                false,
                MAX_VERIFICATION_REPAIR_ATTEMPTS
            )),
            Some(VerificationTerminalReason::RepairBudgetExhausted)
        );
    }
}
