//! Project verification profiles and focused verification-workflow prompts.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::VerificationConfig;
use crate::provider::ReasoningSelection;

mod focus;
mod history;
mod python;

pub(crate) use focus::{Focus, plain_cargo_test};
pub(crate) use history::{CheckHistory, Instability, PastCheck, PastOutcome, UNASKED_LIMIT, about};

/// Why a check run is unstable. Earlier runs are recognised by these texts too,
/// since a later edit changes their status.
pub(crate) const UNSTABLE_CHECK: &str =
    "The check passed only after a no-change rerun and is unstable.";
pub(crate) const UNSTABLE_RUN: &str = "At least one check passed only after a no-change rerun.";

/// When Bonsai may propose or start verification after an edit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerifyAfterEdit {
    Off,
    /// Bonsai runs the checks itself, once and for a limited time, when they
    /// need no approval and the agent has not checked the final files.
    #[default]
    Quick,
    Ask,
    On,
}

impl VerifyAfterEdit {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Quick => "quick",
            Self::Ask => "ask",
            Self::On => "on",
        }
    }
}

/// Which configured verification lane a user requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerificationKind {
    Test,
    Build,
}

impl VerificationKind {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::Build => "build",
        }
    }

    pub(crate) fn from_slash_command(input: &str) -> Option<Self> {
        match input.trim() {
            "/test" => Some(Self::Test),
            "/build" => Some(Self::Build),
            _ => None,
        }
    }

    pub(crate) fn from_label(label: &str) -> Option<Self> {
        match label {
            "test" => Some(Self::Test),
            "build" => Some(Self::Build),
            _ => None,
        }
    }
}

/// One ordered command in a resolved verification profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerificationCheck {
    pub(crate) name: String,
    pub(crate) command: String,
}

/// Resolved project checks after explicit config overrides and manifest detection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct VerificationProfile {
    pub(crate) tests: Vec<VerificationCheck>,
    pub(crate) builds: Vec<VerificationCheck>,
    pub(crate) after_edit: VerifyAfterEdit,
}

/// A resolved slash-command workflow ready to run through the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerificationWorkflow {
    pub(crate) kind: VerificationKind,
    pub(crate) checks: Vec<VerificationCheck>,
    pub(crate) prompt: String,
}

/// Canonical inputs that bind verification evidence to one delivered workspace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct VerificationWorkspaceIdentity {
    /// Canonical Git common-directory path. `None` means the workspace is not
    /// backed by Git; verification remains usable and is bound to a content
    /// fingerprint of the relevant project inputs instead.
    pub(crate) repository_root: Option<String>,
    pub(crate) worktree_root: String,
    pub(crate) project_root: String,
    pub(crate) head_oid: Option<String>,
    pub(crate) index_digest: String,
    pub(crate) tracked_worktree_digest: String,
    pub(crate) untracked_inputs: BTreeMap<String, String>,
    pub(crate) command_cwd: String,
    pub(crate) command_fingerprint: String,
    pub(crate) toolchain_environment_fingerprint: String,
}

impl VerificationWorkspaceIdentity {
    pub(crate) fn digest(&self) -> Result<String, serde_json::Error> {
        let encoded = serde_json::to_vec(self)?;
        Ok(blake3::hash(&encoded).to_hex().to_string())
    }

    /// Whether two checks saw the same files, whatever their commands were.
    pub(crate) fn same_files(&self, other: &Self) -> bool {
        self.worktree_root == other.worktree_root
            && self.head_oid == other.head_oid
            && self.index_digest == other.index_digest
            && self.tracked_worktree_digest == other.tracked_worktree_digest
            && self.untracked_inputs == other.untracked_inputs
    }
}

/// Typed outcome of capturing the workspace inputs for a verification attempt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum VerificationBinding {
    Bound {
        digest: String,
        identity: Box<VerificationWorkspaceIdentity>,
    },
    Blocked {
        reason: VerificationTerminalReason,
    },
}

/// Typed reason why verification did not produce fresh pass/fail evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerificationTerminalReason {
    Irrelevant,
    PolicyDisabled,
    UserSkipped,
    Delegated,
    Cancelled,
    EnvironmentBlocked,
    Interrupted,
    RepeatedDeterministicFailure,
    RepairBudgetExhausted,
    UnstableFailure,
    /// The shell failed, but the exit may belong to a later command.
    CommandChainFailed,
    /// The checks take longer than Bonsai runs them on its own.
    TimeLimit,
    /// The checks would have asked the user first.
    ApprovalNeeded,
}

impl VerificationTerminalReason {
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Irrelevant => "irrelevant",
            Self::PolicyDisabled => "policy_disabled",
            Self::UserSkipped => "user_skipped",
            Self::Delegated => "delegated",
            Self::Cancelled => "cancelled",
            Self::EnvironmentBlocked => "environment_blocked",
            Self::Interrupted => "interrupted",
            Self::RepeatedDeterministicFailure => "repeated_deterministic_failure",
            Self::RepairBudgetExhausted => "repair_budget_exhausted",
            Self::UnstableFailure => "unstable_failure",
            Self::CommandChainFailed => "command_chain_failed",
            Self::TimeLimit => "time_limit",
            Self::ApprovalNeeded => "approval_needed",
        }
    }

    pub(crate) fn from_label(label: &str) -> Option<Self> {
        match label {
            "irrelevant" => Some(Self::Irrelevant),
            "policy_disabled" => Some(Self::PolicyDisabled),
            "user_skipped" => Some(Self::UserSkipped),
            "delegated" => Some(Self::Delegated),
            "cancelled" => Some(Self::Cancelled),
            "environment_blocked" => Some(Self::EnvironmentBlocked),
            "interrupted" => Some(Self::Interrupted),
            "repeated_deterministic_failure" => Some(Self::RepeatedDeterministicFailure),
            "repair_budget_exhausted" => Some(Self::RepairBudgetExhausted),
            "unstable_failure" => Some(Self::UnstableFailure),
            "command_chain_failed" => Some(Self::CommandChainFailed),
            "time_limit" => Some(Self::TimeLimit),
            "approval_needed" => Some(Self::ApprovalNeeded),
            _ => None,
        }
    }
}

/// Persisted state of one configured check in a verification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerificationCheckStatus {
    Pending,
    Passed,
    Failed,
    TimedOut,
}

impl VerificationCheckStatus {
    /// Whether the check ran and did not pass.
    pub(crate) const fn is_failure(self) -> bool {
        matches!(self, Self::Failed | Self::TimedOut)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }

    pub(crate) fn from_label(label: &str) -> Option<Self> {
        match label {
            "pending" => Some(Self::Pending),
            "passed" => Some(Self::Passed),
            "failed" => Some(Self::Failed),
            "timed_out" => Some(Self::TimedOut),
            _ => None,
        }
    }
}

/// Persisted terminal state of a verification workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerificationRunStatus {
    Running,
    Passed,
    Failed,
    Blocked,
    Unstable,
    Stale,
    Incomplete,
    Interrupted,
}

impl VerificationRunStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
            Self::Unstable => "unstable",
            Self::Stale => "stale",
            Self::Incomplete => "incomplete",
            Self::Interrupted => "interrupted",
        }
    }

    pub(crate) fn from_label(label: &str) -> Option<Self> {
        match label {
            "running" => Some(Self::Running),
            "passed" => Some(Self::Passed),
            "failed" => Some(Self::Failed),
            "blocked" => Some(Self::Blocked),
            "unstable" => Some(Self::Unstable),
            "stale" => Some(Self::Stale),
            "incomplete" => Some(Self::Incomplete),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }
}

/// Evidence for one configured command, derived from the Bash tool result.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct VerificationCheckRecord {
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) status: VerificationCheckStatus,
    pub(crate) tool_call_id: Option<String>,
    pub(crate) exit_code: Option<i32>,
    pub(crate) completed_at_ms: Option<i64>,
    pub(crate) attempt_count: u32,
    pub(crate) last_failure_signature: Option<String>,
    pub(crate) binding: Option<VerificationBinding>,
    pub(crate) delivered_binding: Option<VerificationBinding>,
    pub(crate) attempt_timestamps_ms: Vec<i64>,
    pub(crate) failure_signatures: Vec<String>,
    pub(crate) terminal_reason_kind: Option<VerificationTerminalReason>,
    /// The shared cross-process attempt this check's evidence came from, when it
    /// was produced or reused by the verification scheduler. Linked evidence is
    /// authoritative for this session and is not an accidental duplicate.
    pub(crate) shared_job_key: Option<String>,
}

impl VerificationCheckRecord {
    /// The files this check saw, if the run also ended with them.
    pub(crate) fn delivered_identity(&self) -> Option<&VerificationWorkspaceIdentity> {
        match (&self.binding, &self.delivered_binding) {
            (
                Some(VerificationBinding::Bound { digest: seen, .. }),
                Some(VerificationBinding::Bound { digest, identity }),
            ) if seen == digest => Some(identity),
            _ => None,
        }
    }

    /// Record one completed attempt of this check by `tool_call_id` at `now_ms`.
    pub(crate) fn record_attempt(
        &mut self,
        tool_call_id: &str,
        status: VerificationCheckStatus,
        exit_code: Option<i32>,
        now_ms: i64,
    ) {
        self.status = status;
        self.tool_call_id = Some(tool_call_id.to_string());
        self.exit_code = exit_code;
        self.completed_at_ms = Some(now_ms);
        self.attempt_count = self.attempt_count.saturating_add(1);
        self.attempt_timestamps_ms.push(now_ms);
    }
}

/// Evidence that a failed repair caused one request-local reasoning increase.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct VerificationReasoningEscalation {
    pub(crate) from: ReasoningSelection,
    pub(crate) to: ReasoningSelection,
    pub(crate) repair_attempt: u32,
    pub(crate) failure_signature: String,
    pub(crate) occurred_at_ms: i64,
}

/// Durable evidence for a `/test` or `/build` workflow, or for a directly run
/// Bash command that exactly matches a configured verification check.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct VerificationRunRecord {
    pub(crate) kind: VerificationKind,
    pub(crate) status: VerificationRunStatus,
    pub(crate) checks: Vec<VerificationCheckRecord>,
    pub(crate) started_at_ms: i64,
    pub(crate) finished_at_ms: Option<i64>,
    pub(crate) observed_final_workspace: Option<bool>,
    pub(crate) workspace_changes_after_last_check: Vec<String>,
    pub(crate) repair_attempts: u32,
    pub(crate) reasoning_escalations: Vec<VerificationReasoningEscalation>,
    pub(crate) terminal_reason: Option<String>,
    pub(crate) terminal_reason_kind: Option<VerificationTerminalReason>,
    pub(crate) delivered_workspace_binding: Option<VerificationBinding>,
    /// The shared cross-process attempt this run's evidence came from, when the
    /// scheduler produced or reused it.
    pub(crate) shared_job_key: Option<String>,
    /// Bonsai ran these checks after an edit without being asked to. Known only
    /// while the run lasts.
    #[serde(skip)]
    pub(crate) unasked: bool,
}

/// What the latest runs of a check say about the files a session ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FinalResult {
    Passed,
    Failed,
    /// No result could be confirmed, for example after a refusal or a missing input snapshot.
    Blocked,
    /// It ran, but files changed afterwards.
    FilesChanged,
}

impl FinalResult {
    /// What follows the command in "`cargo test` …".
    pub(crate) const fn phrase(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Blocked => "was blocked",
            Self::FilesChanged => "ran before the last change",
        }
    }
}

/// Identify a check separately from its display label. Only project checks
/// can be matched to clean-copy results, which run from the project root.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SessionCheck {
    pub(crate) command: String,
    pub(crate) directory: Option<String>,
    /// Only unchanged root commands can be paired with a clean-copy result.
    pub(crate) root_command: bool,
}

/// Each command once per directory, with what it says about the final files.
pub(crate) fn final_results(runs: &[VerificationRunRecord]) -> Vec<(SessionCheck, FinalResult)> {
    final_results_by(runs, |check| {
        let directory = [&check.binding, &check.delivered_binding]
            .into_iter()
            .find_map(|binding| match binding {
                Some(VerificationBinding::Bound { identity, .. }) => Some(identity),
                _ => None,
            })
            .and_then(|identity| {
                let cwd = Path::new(&identity.command_cwd);
                let root = Path::new(&identity.project_root);
                if cwd == root {
                    return None;
                }
                // Never include an absolute working directory in a shareable report.
                Some(
                    cwd.strip_prefix(root)
                        .ok()
                        .and_then(Path::to_str)
                        .unwrap_or("outside project")
                        .to_string(),
                )
            });
        SessionCheck {
            command: command_key(&check.command),
            root_command: directory.is_none(),
            directory,
        }
    })
}

/// Compare spacing between plain shell words only. Quoting, escapes, line
/// breaks and other shell syntax need exact matches. Never execute this key.
pub(crate) fn command_key(command: &str) -> String {
    if command
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b" \t_./:=,+@%-".contains(&b))
    {
        one_line(command)
    } else {
        command.to_owned()
    }
}

/// Pick the latest result on the final files for each key. A display label
/// can group checks in a summary. Replaying a check needs the original
/// command and its working directory, including significant whitespace.
pub(crate) fn final_results_by<'a, K: PartialEq>(
    runs: &'a [VerificationRunRecord],
    key: impl Fn(&'a VerificationCheckRecord) -> K,
) -> Vec<(K, FinalResult)> {
    let final_files = runs
        .last()
        .and_then(|run| run.checks.last())
        .and_then(VerificationCheckRecord::delivered_identity);
    let mut results: Vec<(K, FinalResult)> = Vec::new();
    for check in runs.iter().flat_map(|run| &run.checks).rev() {
        if check.status == VerificationCheckStatus::Pending {
            continue;
        }
        let result = match (&check.binding, &check.delivered_binding) {
            (
                Some(VerificationBinding::Bound { identity: seen, .. }),
                Some(VerificationBinding::Bound { identity: end, .. }),
            ) if !seen.same_files(end)
                || final_files.is_some_and(|files| !seen.same_files(files)) =>
            {
                FinalResult::FilesChanged
            }
            _ if final_files.is_none() || check.delivered_identity().is_none() => {
                FinalResult::Blocked
            }
            _ if check.status.is_failure() => FinalResult::Failed,
            _ => FinalResult::Passed,
        };
        let command = key(check);
        match results.iter_mut().find(|(known, _)| *known == command) {
            // An older run that saw the final files says more.
            Some((_, known))
                if *known == FinalResult::FilesChanged
                    && matches!(result, FinalResult::Passed | FinalResult::Failed) =>
            {
                *known = result
            }
            Some(_) => {}
            None => results.push((command, result)),
        }
    }
    results.reverse();
    results
}

/// A check command with its whitespace evened out, for comparing.
pub(crate) fn one_line(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl VerificationRunRecord {
    /// Command success alone does not establish which files were tested.
    pub(crate) fn commands_passed(&self) -> bool {
        !self.checks.is_empty()
            && self.checks.iter().all(|check| {
                check.status == VerificationCheckStatus::Passed && check.exit_code == Some(0)
            })
    }

    /// Why Bonsai left the checks after an edit to the user, if it did.
    pub(crate) fn left_to_the_user(&self) -> Option<&str> {
        matches!(
            self.terminal_reason_kind,
            Some(
                VerificationTerminalReason::TimeLimit | VerificationTerminalReason::ApprovalNeeded
            )
        )
        .then_some(self.terminal_reason.as_deref())
        .flatten()
    }

    pub(crate) fn final_files_unconfirmed(&self) -> bool {
        self.status == VerificationRunStatus::Blocked
            && self.terminal_reason_kind == Some(VerificationTerminalReason::EnvironmentBlocked)
            && self.commands_passed()
    }

    pub(crate) fn running(kind: VerificationKind, checks: &[VerificationCheck]) -> Self {
        Self {
            kind,
            status: VerificationRunStatus::Running,
            checks: checks
                .iter()
                .map(|check| VerificationCheckRecord {
                    name: check.name.clone(),
                    command: check.command.clone(),
                    status: VerificationCheckStatus::Pending,
                    tool_call_id: None,
                    exit_code: None,
                    completed_at_ms: None,
                    attempt_count: 0,
                    last_failure_signature: None,
                    binding: None,
                    delivered_binding: None,
                    attempt_timestamps_ms: Vec::new(),
                    failure_signatures: Vec::new(),
                    terminal_reason_kind: None,
                    shared_job_key: None,
                })
                .collect(),
            started_at_ms: crate::util::time::now_ms(),
            finished_at_ms: None,
            observed_final_workspace: None,
            workspace_changes_after_last_check: Vec::new(),
            repair_attempts: 0,
            reasoning_escalations: Vec::new(),
            terminal_reason: None,
            terminal_reason_kind: None,
            unasked: false,
            delivered_workspace_binding: None,
            shared_job_key: None,
        }
    }
}

impl VerificationWorkflow {
    /// Run `check` before the others.
    pub(crate) fn put_first(&mut self, check: VerificationCheck) {
        self.checks.insert(0, check);
        self.prompt = checks_prompt(self.kind, &self.checks);
    }
}

/// Have the agent run `checks` in order and repair what fails.
fn checks_prompt(kind: VerificationKind, checks: &[VerificationCheck]) -> String {
    let ordered = checks
        .iter()
        .enumerate()
        .map(|(index, check)| format!("{}. {}: {:?}", index + 1, check.name, check.command))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Run the configured {} verification profile against the current workspace.\n\nOrdered checks:\n{}\n\nRules:\n- Run each command once, in order, through the bash tool so normal permissions, sandboxing, hooks, cancellation, and evidence capture apply. Write it exactly as listed, in a call of its own: long output is shortened for you, and a check does not count when another command hides its exit status.\n- Before a failure, do not edit files, install dependencies, or change configuration.\n- A failed check produces a typed recovery event. Follow only that event: make its bounded focused repair or perform its one no-change flaky rerun, then rerun the exact failed command.\n- Do not advance to later checks until the failed check passes. Bonsai stops repeated deterministic failures and exhausted repair budgets.\n- Record the final git status after the checks so the report states whether they observed the current workspace.\n- Finish with a concise pass/fail report listing every executed and skipped check; never describe an unstable pass as stable.",
        kind.label(),
        ordered,
    )
}

impl VerificationProfile {
    pub(crate) fn resolve(project_root: &Path, config: &VerificationConfig) -> Self {
        let detected = Self::detect(project_root, config.test.is_none());
        Self {
            tests: configured_checks(config.test.as_deref(), detected.tests, "test"),
            builds: configured_checks(config.build.as_deref(), detected.builds, "build"),
            after_edit: config.after_edit,
        }
    }

    pub(crate) fn checks(&self, kind: VerificationKind) -> &[VerificationCheck] {
        match kind {
            VerificationKind::Test => &self.tests,
            VerificationKind::Build => &self.builds,
        }
    }

    pub(crate) fn workflow_prompt(&self, kind: VerificationKind) -> Result<String, String> {
        let checks = self.checks(kind);
        if checks.is_empty() {
            return Err(format!(
                "No {} verification checks were detected or configured. Add `[verification].{}` commands to .bonsai/config.toml.",
                kind.label(),
                kind.label(),
            ));
        }

        Ok(checks_prompt(kind, checks))
    }

    /// The commands a "Run checks" request runs: `kind`, or the tests with the
    /// build as fallback. `None` when the project has no such command.
    pub(crate) fn check_run(&self, kind: Option<VerificationKind>) -> Option<VerificationWorkflow> {
        let kind = kind.unwrap_or(if self.tests.is_empty() {
            VerificationKind::Build
        } else {
            VerificationKind::Test
        });
        let checks = self.checks(kind);
        if checks.is_empty() {
            return None;
        }
        let commands = checks
            .iter()
            .map(|check| format!("`{}`", check.command))
            .collect::<Vec<_>>()
            .join(", ");
        let subject = match kind {
            VerificationKind::Test => "tests",
            VerificationKind::Build => "build",
        };
        Some(VerificationWorkflow {
            kind,
            checks: checks.to_vec(),
            prompt: format!("Run the {subject}: {commands}"),
        })
    }

    fn detect(project_root: &Path, detect_python_tests: bool) -> Self {
        let mut profile = Self::default();
        if project_root.join("Cargo.toml").is_file() {
            let locked = project_root.join("Cargo.lock").is_file();
            let locked_arg = if locked { " --locked" } else { "" };
            profile.tests.push(VerificationCheck {
                name: "Rust tests".to_string(),
                command: format!("cargo test{locked_arg}"),
            });
            profile.builds.push(VerificationCheck {
                name: "Rust build".to_string(),
                command: format!("cargo build{locked_arg}"),
            });
        }
        if let Some(scripts) = package_scripts(project_root) {
            let runner = node_package_runner(project_root);
            if scripts.contains("test") {
                profile.tests.push(VerificationCheck {
                    name: "JavaScript tests".to_string(),
                    command: runner.script_command("test"),
                });
            }
            if scripts.contains("build") {
                profile.builds.push(VerificationCheck {
                    name: "JavaScript build".to_string(),
                    command: runner.script_command("build"),
                });
            }
        }
        if project_root.join("go.mod").is_file() {
            profile.tests.push(VerificationCheck {
                name: "Go tests".to_string(),
                command: "go test ./...".to_string(),
            });
            profile.builds.push(VerificationCheck {
                name: "Go build".to_string(),
                command: "go build ./...".to_string(),
            });
        }
        if let Some(project) = python::detect(project_root, detect_python_tests) {
            if let Some(command) = project.test_command {
                profile.tests.push(VerificationCheck {
                    name: "Python tests".to_string(),
                    command: command.to_string(),
                });
            }
            if project.has_build_system {
                profile.builds.push(VerificationCheck {
                    name: "Python build".to_string(),
                    command: "python -m build".to_string(),
                });
            }
        }
        profile
    }
}

pub(crate) fn resolve_slash_command(
    input: &str,
    project_root: &Path,
    config: &VerificationConfig,
) -> Result<Option<VerificationWorkflow>, String> {
    let Some(kind) = VerificationKind::from_slash_command(input) else {
        return Ok(None);
    };
    let profile = VerificationProfile::resolve(project_root, config);
    let prompt = profile.workflow_prompt(kind)?;
    Ok(Some(VerificationWorkflow {
        kind,
        checks: profile.checks(kind).to_vec(),
        prompt,
    }))
}

#[derive(Debug, Clone, Copy)]
enum NodePackageRunner {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl NodePackageRunner {
    fn script_command(self, script: &str) -> String {
        match (self, script) {
            (Self::Npm, "test") => "npm test".to_string(),
            (Self::Npm, script) => format!("npm run {script}"),
            (Self::Pnpm, script) => format!("pnpm {script}"),
            (Self::Yarn, script) => format!("yarn {script}"),
            (Self::Bun, script) => format!("bun run {script}"),
        }
    }
}

fn node_package_runner(project_root: &Path) -> NodePackageRunner {
    if project_root.join("pnpm-lock.yaml").is_file() {
        NodePackageRunner::Pnpm
    } else if project_root.join("yarn.lock").is_file() {
        NodePackageRunner::Yarn
    } else if project_root.join("bun.lock").is_file() || project_root.join("bun.lockb").is_file() {
        NodePackageRunner::Bun
    } else {
        NodePackageRunner::Npm
    }
}

fn package_scripts(project_root: &Path) -> Option<std::collections::BTreeSet<String>> {
    let content = std::fs::read_to_string(project_root.join("package.json")).ok()?;
    // npm accepts a leading UTF-8 BOM from Windows editors.
    let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
    let document = serde_json::from_str::<serde_json::Value>(content).ok()?;
    // npm can exit successfully for a blank script without running a check.
    let scripts = document.get("scripts")?.as_object()?;
    Some(
        scripts
            .iter()
            .filter(|(_, value)| value.as_str().is_some_and(|s| !s.trim().is_empty()))
            .map(|(name, _)| name.clone())
            .collect(),
    )
}

fn configured_checks(
    configured: Option<&[String]>,
    detected: Vec<VerificationCheck>,
    kind: &str,
) -> Vec<VerificationCheck> {
    let Some(configured) = configured else {
        return detected;
    };
    configured
        .iter()
        .filter(|command| !command.trim().is_empty())
        .enumerate()
        .map(|(index, command)| VerificationCheck {
            name: format!("Configured {kind} {}", index + 1),
            // Whitespace can belong to the last argument. Trim only to
            // recognize blank entries, never to prepare a command.
            command: command.clone(),
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod test_utils {
    use super::VerificationRunRecord;

    /// A check bound to real files without executing the command.
    pub(crate) async fn observed_check(
        root: &std::path::Path,
        cwd: &std::path::Path,
        command: &str,
        status: &str,
    ) -> VerificationRunRecord {
        use crate::agent::{WorkspaceCapture, capture_verification_workspace_identity};
        use crate::verification::{VerificationBinding, test_utils::run};

        let identity =
            capture_verification_workspace_identity(root, cwd, command, WorkspaceCapture::Git)
                .await
                .unwrap();
        let bound = VerificationBinding::Bound {
            digest: identity.digest().unwrap(),
            identity: Box::new(identity),
        };
        let mut record = run(command, status, "a", "a");
        record.checks[0].tool_call_id = Some("call".into());
        record.checks[0].binding = Some(bound.clone());
        record.checks[0].delivered_binding = Some(bound.clone());
        record.delivered_workspace_binding = Some(bound);
        record
    }

    /// One check that saw the files `seen`, in a run that ended with `delivered`.
    pub(crate) fn run(
        command: &str,
        status: &str,
        seen: &str,
        delivered: &str,
    ) -> VerificationRunRecord {
        let binding = |files: &str| {
            serde_json::json!({
                "state": "bound",
                "digest": format!("{command} {files}"),
                "identity": {
                    "repository_root": "/repo/.git", "worktree_root": "/repo",
                    "project_root": "/repo", "head_oid": "c1", "index_digest": "i",
                    "tracked_worktree_digest": files, "untracked_inputs": {},
                    "command_cwd": "/repo", "command_fingerprint": command,
                    "toolchain_environment_fingerprint": "t"
                }
            })
        };
        serde_json::from_value(serde_json::json!({
            "kind": "test", "status": status,
            "checks": [{
                "name": command, "command": command, "status": status, "tool_call_id": null,
                "exit_code": i32::from(status != "passed"), "completed_at_ms": 1,
                "attempt_count": 1, "last_failure_signature": null, "binding": binding(seen),
                "delivered_binding": binding(delivered), "attempt_timestamps_ms": [1],
                "failure_signatures": [], "terminal_reason_kind": null, "shared_job_key": null
            }],
            "started_at_ms": 1, "finished_at_ms": 2, "observed_final_workspace": true,
            "workspace_changes_after_last_check": [], "repair_attempts": 0,
            "reasoning_escalations": [], "terminal_reason": null, "terminal_reason_kind": null,
            "delivered_workspace_binding": binding(delivered), "shared_job_key": null
        }))
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_locked_rust_profiles() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        std::fs::write(root.path().join("Cargo.lock"), "").unwrap();

        let profile = VerificationProfile::resolve(root.path(), &VerificationConfig::default());

        assert_eq!(profile.tests[0].command, "cargo test --locked");
        assert_eq!(profile.builds[0].command, "cargo build --locked");
        assert_eq!(profile.after_edit, VerifyAfterEdit::Quick);
    }

    #[test]
    fn configured_checks_keep_significant_whitespace_and_skip_blank_entries() {
        let root = tempfile::tempdir().unwrap();
        let command = r"python verify.py invoice\ ";
        let config = VerificationConfig {
            test: Some(vec!["   ".into(), command.into()]),
            build: Some(vec![command.into(), "\t".into()]),
            ..VerificationConfig::default()
        };
        let profile = VerificationProfile::resolve(root.path(), &config);
        for kind in [VerificationKind::Test, VerificationKind::Build] {
            let workflow = profile.check_run(Some(kind)).unwrap();
            assert_eq!(workflow.checks.len(), 1);
            assert_eq!(workflow.checks[0].command, command);
        }
    }

    #[test]
    fn explicit_order_replaces_detection_and_blank_list_disables_lane() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        let config = VerificationConfig {
            test: Some(vec![
                "cargo test unit".into(),
                "cargo test integration".into(),
            ]),
            build: Some(Vec::new()),
            after_edit: VerifyAfterEdit::On,
        };

        let profile = VerificationProfile::resolve(root.path(), &config);

        assert_eq!(
            profile
                .tests
                .iter()
                .map(|check| check.command.as_str())
                .collect::<Vec<_>>(),
            ["cargo test unit", "cargo test integration"]
        );
        assert!(profile.builds.is_empty());
        assert_eq!(profile.after_edit, VerifyAfterEdit::On);
    }

    #[test]
    fn workflow_prompt_is_bounded_and_names_skipped_checks() {
        let profile = VerificationProfile {
            tests: vec![VerificationCheck {
                name: "unit".into(),
                command: "cargo test --locked".into(),
            }],
            ..VerificationProfile::default()
        };

        let prompt = profile.workflow_prompt(VerificationKind::Test).unwrap();

        assert!(prompt.contains("Run each command once"));
        assert!(prompt.contains("typed recovery event"));
        assert!(prompt.contains("stops repeated deterministic failures"));
        assert!(prompt.contains("executed and skipped check"));
    }

    #[test]
    fn node_scripts_require_nonblank_commands_for_each_profile() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("package.json");
        std::fs::write(root.path().join("pnpm-lock.yaml"), "").unwrap();
        let resolve = || VerificationProfile::resolve(root.path(), &VerificationConfig::default());
        for value in [r#""""#, r#""  \t\r\n""#, "false", "null", "[]", "{}"] {
            let scripts = format!(r#"{{"scripts":{{"test":{value},"build":" tsc "}}}}"#);
            std::fs::write(&package, format!("\u{feff}{scripts}\r\n")).unwrap();
            let profile = resolve();
            assert!(profile.tests.is_empty(), "{value}");
            assert_eq!(profile.builds[0].command, "pnpm build");
        }

        std::fs::write(
            &package,
            r#"{"scripts":{"test":"node --test","build":" "}}"#,
        )
        .unwrap();
        std::fs::write(root.path().join("go.mod"), "module example.test/x\n").unwrap();
        let profile = resolve();
        assert_eq!(profile.tests[0].command, "pnpm test");
        assert_eq!(profile.tests[1].command, "go test ./...");
        assert_eq!(profile.builds.len(), 1);
        assert_eq!(profile.builds[0].command, "go build ./...");

        let config = VerificationConfig {
            build: Some(vec!["make compile".into()]),
            ..Default::default()
        };
        let explicit = VerificationProfile::resolve(root.path(), &config);
        assert_eq!(explicit.builds[0].command, "make compile");
    }

    #[test]
    fn node_scripts_with_a_utf8_bom_still_run_alongside_go() {
        let root = tempfile::TempDir::new().unwrap();
        let package = root.path().join("package.json");
        let scripts = r#"{"scripts":{"test":"node --test","build":"tsc"}}"#;
        std::fs::write(&package, format!("\u{feff}{scripts}\r\n")).unwrap();
        std::fs::write(root.path().join("go.mod"), "module example.test/x\n").unwrap();

        let profile = VerificationProfile::resolve(root.path(), &VerificationConfig::default());
        assert_eq!(profile.tests.len(), 2);
        assert_eq!(profile.tests[0].command, "npm test");
        assert_eq!(profile.tests[1].command, "go test ./...");
        assert_eq!(profile.builds.len(), 2);
        assert_eq!(profile.builds[0].command, "npm run build");
        assert_eq!(profile.builds[1].command, "go build ./...");

        // A byte-order mark is only valid at the start of the file.
        std::fs::write(&package, format!(" \u{feff}{scripts}")).unwrap();
        assert!(package_scripts(root.path()).is_none());
    }

    #[test]
    fn detects_node_go_and_python_in_stable_order() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(
            root.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","build":"tsc"}}"#,
        )
        .unwrap();
        std::fs::write(root.path().join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(root.path().join("go.mod"), "module example.test/x\n").unwrap();
        std::fs::create_dir(root.path().join("tests")).unwrap();
        std::fs::write(
            root.path().join("pyproject.toml"),
            "[build-system]\nrequires=[]\n",
        )
        .unwrap();

        let profile = VerificationProfile::resolve(root.path(), &VerificationConfig::default());

        assert_eq!(
            profile
                .tests
                .iter()
                .map(|check| check.command.as_str())
                .collect::<Vec<_>>(),
            ["pnpm test", "go test ./...", "python -m pytest"]
        );
        assert_eq!(
            profile
                .builds
                .iter()
                .map(|check| check.command.as_str())
                .collect::<Vec<_>>(),
            ["pnpm build", "go build ./...", "python -m build"]
        );
    }

    #[test]
    fn a_check_run_prefers_tests_and_falls_back_to_the_build() {
        let check = |command: &str| VerificationCheck {
            name: command.into(),
            command: command.into(),
        };
        let mut profile = VerificationProfile::default();
        assert!(profile.check_run(None).is_none());

        profile.builds.push(check("make"));
        let build = profile.check_run(None).unwrap();
        assert_eq!(build.kind, VerificationKind::Build);
        assert_eq!(build.prompt, "Run the build: `make`");
        assert!(profile.check_run(Some(VerificationKind::Test)).is_none());

        profile
            .tests
            .extend([check("make unit"), check("make e2e")]);
        let tests = profile.check_run(None).unwrap();
        assert_eq!(tests.kind, VerificationKind::Test);
        assert_eq!(tests.prompt, "Run the tests: `make unit`, `make e2e`");
    }

    #[test]
    fn slash_expansion_is_exact_and_preserves_other_prompts() {
        let root = tempfile::TempDir::new().unwrap();
        std::fs::write(root.path().join("Cargo.toml"), "[package]\nname='x'\n").unwrap();

        assert!(
            resolve_slash_command("/test", root.path(), &VerificationConfig::default())
                .unwrap()
                .is_some()
        );
        assert!(
            resolve_slash_command("/test unit", root.path(), &VerificationConfig::default())
                .unwrap()
                .is_none()
        );
    }
}
