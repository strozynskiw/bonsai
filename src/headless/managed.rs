//! Managed-subagent mode for `bonsai -p`.
//!
//! A caller agent delegating work to Bonsai wants a small, fixed answer and
//! hard guarantees instead of a transcript. These options provide them:
//!
//! - `--report brief` keeps stdout to one [`BriefReport`] object; everything
//!   else stays in the session store.
//! - `--verify <cmd>` runs caller-owned checks after the agent finishes and
//!   feeds failures back to it up to `--verify-retries` times.
//! - `--scope <glob>` is a hard write allow-list (see
//!   [`crate::tool::write_scope`]), re-checked against the working tree after
//!   every attempt so shell writes are caught too.
//! - `--summary-max-chars` and the fixed report template keep the summary short.
//! - `--blocker-exit` makes "I need a decision" a first-class outcome with its
//!   own exit code instead of a guess.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::HeadlessStatus;
use super::output_schema::{CheckedAnswer, SHAPE_RETRIES};
use crate::recovery::{ChangeKind, ChangedFile, RecoveryWorkspace};
use crate::tool::write_scope::WriteScope;

/// Attempts and verification evidence belonging to one admitted task.
#[derive(Debug)]
pub(super) struct ManagedAttempts {
    pub(super) result: anyhow::Result<crate::agent::AgentRunResult>,
    pub(super) checks: ManagedChecks,
    pub(super) retries: usize,
    /// How the final answer fits `--output-schema`, when one was given.
    pub(super) answer: Option<CheckedAnswer>,
}

impl super::HeadlessRun {
    pub(super) async fn run_attempts(
        &mut self,
        admission: &mut super::RunAdmission,
    ) -> ManagedAttempts {
        let baseline = if self.prepared.write_scope.is_some() {
            scope_baseline(&self.prepared.project_root).await
        } else {
            HashSet::new()
        };
        let mut result = self.initial_attempt(admission).await;
        let mut checks = ManagedChecks::default();
        let mut retries = 0;
        let mut answer = None;
        let mut shape_retries = 0;
        while let Some(output) = checkable_output(&result) {
            if self.config.managed.blocker_exit && split_blocker(output).1.is_some() {
                answer = None;
                break;
            }
            // The shape is the cheap check, so it is settled first.
            answer = self
                .config
                .output_schema
                .as_ref()
                .map(|schema| schema.check(output));
            if let Some(Err(problems)) = &answer
                && shape_retries < SHAPE_RETRIES
                && !admission.cancellation.is_cancelled()
            {
                shape_retries += 1;
                let prompt = super::output_schema::retry_prompt(problems);
                result = self.follow_up(prompt, admission).await;
                continue;
            }
            if !self.config.managed.needs_checks() {
                break;
            }
            checks = run_checks(
                &self.prepared.project_root,
                &self.config.managed.verify,
                self.prepared.write_scope.as_ref(),
                &baseline,
                self.config.max_tool_duration,
                &admission.cancellation,
            )
            .await;
            if checks.passed()
                || retries >= self.config.managed.verify_retries
                || admission.cancellation.is_cancelled()
            {
                break;
            }
            retries += 1;
            let prompt = checks.retry_prompt(retries, self.config.managed.verify_retries);
            result = self.follow_up(prompt, admission).await;
        }
        if checkable_output(&result).is_none() {
            answer = None;
        }
        ManagedAttempts {
            result,
            checks,
            retries,
            answer,
        }
    }

    /// Send the agent back to its work in the same task.
    async fn follow_up(
        &mut self,
        prompt: String,
        admission: &super::RunAdmission,
    ) -> anyhow::Result<crate::agent::AgentRunResult> {
        use crate::runtime::execution::{ExecutionContext, ExecutionInput, ExecutionRequest};
        ExecutionRequest::new(ExecutionInput::Prompt(crate::agent::UserInput::from_text(
            prompt,
        )))
        .execute(
            &mut self.prepared.runtime.agent,
            ExecutionContext::new(admission.cancellation.clone().into(), self.sink.clone()),
        )
        .await
    }

    async fn initial_attempt(
        &mut self,
        admission: &mut super::RunAdmission,
    ) -> anyhow::Result<crate::agent::AgentRunResult> {
        use crate::runtime::execution::{ExecutionContext, ExecutionInput, ExecutionRequest};
        if let Some(exhaustion) = admission.lease.start().timeout.preflight() {
            return Err(anyhow::Error::new(exhaustion));
        }
        let input = match admission.verification.take() {
            Some(workflow) => ExecutionInput::Verification(workflow),
            None => {
                let mut input = crate::agent::UserInput::from_text(&self.prepared.prompt);
                input.checkpoint_position = Some(self.prepared.transcript_prefix.len());
                ExecutionInput::Prompt(input)
            }
        };
        ExecutionRequest::new(input)
            .execute(
                &mut self.prepared.runtime.agent,
                ExecutionContext::new(admission.cancellation.clone().into(), self.sink.clone()),
            )
            .await
    }
}

fn checkable_output(result: &anyhow::Result<crate::agent::AgentRunResult>) -> Option<&str> {
    use crate::agent::{AgentRunResult, CompletionFailureOutcome};
    match result {
        Ok(AgentRunResult::Completed(output)) => Some(output),
        Ok(AgentRunResult::Incomplete { output, failure })
            if failure.outcome == CompletionFailureOutcome::Unverified =>
        {
            Some(output)
        }
        _ => None,
    }
}

pub(super) fn final_outcome(
    status: HeadlessStatus,
    options: &ManagedRunOptions,
    checks: &ManagedChecks,
    retries: usize,
    output: &str,
) -> (HeadlessStatus, Option<ManagedOutcome>) {
    if !options.is_active() {
        return (status, None);
    }
    let (body, blocker) = if options.blocker_exit {
        split_blocker(output)
    } else {
        (output.to_owned(), None)
    };
    let adjusted = adjust_status(status, options, checks, blocker.as_deref());
    let (brief_status, exit_code) = brief_status(adjusted, options, blocker.as_deref());
    (
        adjusted,
        Some(ManagedOutcome {
            status: brief_status,
            exit_code,
            summary: compact_summary(&body, options.summary_cap()),
            blocker,
            verification: checks.verification.clone(),
            verify_retries_used: retries,
            scope_violations: checks.scope_violations.clone(),
        }),
    )
}

/// Exit code for a run that stopped on a caller decision (`--blocker-exit`).
pub(crate) const BLOCKER_EXIT_CODE: i32 = 4;
/// Summary cap applied by `--report brief` when `--summary-max-chars` is unset.
pub(crate) const DEFAULT_BRIEF_SUMMARY_CHARS: usize = 1_200;
/// Schema version of the brief stdout object.
const BRIEF_SCHEMA_VERSION: u32 = 1;
const VERIFY_TAIL_LINES: usize = 20;
const DEFAULT_VERIFY_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const BLOCKER_PREFIX: &str = "BLOCKER:";
const TEMPLATE_HEADINGS: [&str; 4] = [
    "Done:",
    "Not done:",
    "Deviations from brief:",
    "Open questions:",
];

/// What `bonsai -p` writes to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ReportMode {
    /// The normal `--output-format` stream.
    #[default]
    Full,
    /// A single [`BriefReport`] JSON object and nothing else.
    Brief,
}

impl ReportMode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "full" => Some(Self::Full),
            "brief" => Some(Self::Brief),
            _ => None,
        }
    }
}

/// Managed-subagent options parsed from the headless command line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct ManagedRunOptions {
    pub report: ReportMode,
    pub verify: Vec<String>,
    pub verify_retries: usize,
    pub scope: Vec<String>,
    pub summary_max_chars: Option<usize>,
    pub blocker_exit: bool,
}

impl ManagedRunOptions {
    /// Whether any managed behavior was requested.
    pub(crate) fn is_active(&self) -> bool {
        self.report == ReportMode::Brief
            || !self.verify.is_empty()
            || !self.scope.is_empty()
            || self.summary_max_chars.is_some()
            || self.blocker_exit
    }

    /// Whether the runner must check the result after each agent attempt.
    pub(crate) fn needs_checks(&self) -> bool {
        !self.verify.is_empty() || !self.scope.is_empty()
    }

    /// The summary cap in force, if any.
    pub(crate) fn summary_cap(&self) -> Option<usize> {
        self.summary_max_chars.or(match self.report {
            ReportMode::Brief => Some(DEFAULT_BRIEF_SUMMARY_CHARS),
            ReportMode::Full => None,
        })
    }

    /// Whether the run asks the agent for the fixed report template.
    fn wants_template(&self) -> bool {
        self.summary_cap().is_some()
    }

    /// System-prompt contract describing the managed run to the agent.
    pub(crate) fn system_prompt_contract(&self) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let mut lines = vec![
            "You are running as a managed subagent for another agent. Work autonomously; nobody will answer questions mid-run.".to_string(),
        ];
        if !self.scope.is_empty() {
            lines.push(format!(
                "Write scope: you may only create, edit, or delete files matching {}. Writes elsewhere are rejected and fail the run; this includes shell commands. If the task needs changes outside the scope, do not make them; report it under deviations.",
                self.scope
                    .iter()
                    .map(|pattern| format!("`{pattern}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.verify.is_empty() {
            lines.push(format!(
                "When you finish, the caller runs these checks and sends failures back to you: {}. Make them pass.",
                self.verify
                    .iter()
                    .map(|command| format!("`{command}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if self.blocker_exit {
            lines.push(format!(
                "If you cannot continue without a decision only the caller can make, do not guess and do not use the question tool: stop, and make the last line of your final message `{BLOCKER_PREFIX} <one specific question>`. Omit that line otherwise."
            ));
        }
        if let Some(cap) = self.summary_cap().filter(|_| self.wants_template()) {
            lines.push(format!(
                "End your final message with exactly this template, the whole message under {cap} characters, one short line per item, `none` when empty:\n{}",
                TEMPLATE_HEADINGS
                    .iter()
                    .map(|heading| format!("{heading} ..."))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        Some(lines.join("\n"))
    }
}

/// Final status reported by the brief object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BriefStatus {
    Succeeded,
    Failed,
    Blocked,
    BudgetExhausted,
}

/// One caller-owned `--verify` command result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct VerifyCheck {
    pub cmd: String,
    /// Process exit code; `None` when it timed out, was cancelled, or was killed.
    pub exit: Option<i32>,
    /// Last lines of combined output, only for a failing check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
}

impl VerifyCheck {
    fn passed(&self) -> bool {
        self.exit == Some(0)
    }
}

/// Everything the managed runner decided, attached to the final output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ManagedOutcome {
    pub status: BriefStatus,
    pub exit_code: i32,
    pub summary: String,
    pub blocker: Option<String>,
    pub verification: Vec<VerifyCheck>,
    /// Verification attempts the agent was sent back for.
    pub verify_retries_used: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scope_violations: Vec<String>,
}

/// Result of the post-attempt checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ManagedChecks {
    pub verification: Vec<VerifyCheck>,
    pub scope_violations: Vec<String>,
}

impl ManagedChecks {
    pub(crate) fn passed(&self) -> bool {
        self.scope_violations.is_empty() && self.verification.iter().all(VerifyCheck::passed)
    }

    /// The follow-up prompt that sends the agent back to fix failures.
    pub(crate) fn retry_prompt(&self, attempt: usize, retries: usize) -> String {
        let mut prompt = format!(
            "Managed checks failed after your last attempt (retry {attempt} of {retries}). If an edit is needed, fix the problems below without widening the change. End with the same kind of final message again.\n"
        );
        for check in self.verification.iter().filter(|check| !check.passed()) {
            let exit = check.exit.map_or_else(
                || "did not finish".to_string(),
                |code| format!("exited {code}"),
            );
            prompt.push_str(&format!("\n`{}` {exit}.", check.cmd));
            if let Some(tail) = check.tail.as_deref() {
                prompt.push_str(&format!(" Last lines:\n```\n{tail}\n```\n"));
            }
        }
        if !self.scope_violations.is_empty() {
            prompt.push_str(&format!(
                "\nThese files changed outside the allowed --scope; restore them to their original state: {}\n",
                self.scope_violations.join(", ")
            ));
        }
        prompt
    }

    /// One-line failure detail for the persisted task outcome.
    pub(crate) fn failure_detail(&self) -> Option<String> {
        if self.passed() {
            return None;
        }
        let mut parts: Vec<String> = self
            .verification
            .iter()
            .filter(|check| !check.passed())
            .map(|check| {
                format!(
                    "verify `{}` {}",
                    check.cmd,
                    check.exit.map_or_else(
                        || "did not finish".to_string(),
                        |code| format!("exited {code}")
                    )
                )
            })
            .collect();
        if !self.scope_violations.is_empty() {
            parts.push(format!(
                "writes outside --scope: {}",
                self.scope_violations.join(", ")
            ));
        }
        Some(parts.join("; "))
    }
}

/// Repository-relative paths already dirty before the run, which a
/// non-isolated scope check must not blame on the agent.
pub(crate) async fn scope_baseline(project_root: &Path) -> HashSet<String> {
    match crate::recovery::working_tree_changes(project_root).await {
        Ok((_, changes)) => changes.into_iter().map(|change| change.path).collect(),
        Err(_) => HashSet::new(),
    }
}

/// Run the caller's checks against the current state of `project_root`.
pub(crate) async fn run_checks(
    project_root: &Path,
    commands: &[String],
    scope: Option<&WriteScope>,
    scope_baseline: &HashSet<String>,
    timeout: Option<Duration>,
    cancel: &CancellationToken,
) -> ManagedChecks {
    let scope_violations = match scope {
        Some(scope) => scope_violations(project_root, scope, scope_baseline).await,
        None => Vec::new(),
    };
    let mut verification = Vec::with_capacity(commands.len());
    for command in commands {
        let check = run_verify_command(
            project_root,
            command,
            timeout.unwrap_or(DEFAULT_VERIFY_TIMEOUT),
            cancel,
        )
        .await;
        verification.push(check);
    }
    ManagedChecks {
        verification,
        scope_violations,
    }
}

async fn scope_violations(
    project_root: &Path,
    scope: &WriteScope,
    baseline: &HashSet<String>,
) -> Vec<String> {
    let (repository_root, changes) = match crate::recovery::working_tree_changes(project_root).await
    {
        Ok(changes) => changes,
        Err(error) => {
            return vec![format!(
                "(scope check unavailable: {})",
                crate::redact::redact(&format!("{error:#}"))
            )];
        }
    };
    let mut violations: Vec<String> = changes
        .into_iter()
        .filter(|change| !baseline.contains(&change.path))
        .filter(|change| {
            let absolute = repository_root.join(&change.path);
            !scope
                .relative_path(&absolute)
                .is_some_and(|relative| scope.allows_relative(&relative))
        })
        .map(|change| change.path)
        .collect();
    violations.sort();
    violations
}

async fn run_verify_command(
    project_root: &Path,
    command: &str,
    timeout: Duration,
    cancel: &CancellationToken,
) -> VerifyCheck {
    let failed = |tail: String| VerifyCheck {
        cmd: command.to_string(),
        exit: None,
        tail: Some(tail),
    };
    if cancel.is_cancelled() {
        return failed("not run: the run was cancelled".to_string());
    }
    let mut process = tokio::process::Command::new("sh");
    process
        .arg("-c")
        // Merge stderr into stdout inside the shell so the tail keeps order.
        .arg(format!("{{ {command}\n}} 2>&1"))
        .current_dir(project_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::process_group::configure(&mut process);
    let child = match process.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("failed to start: {error}")),
    };
    let mut guard = crate::process_group::ProcessGroupGuard::new(child.id());
    let output = tokio::select! {
        output = tokio::time::timeout(timeout, child.wait_with_output()) => output,
        () = cancel.cancelled() => return failed("cancelled before it finished".to_string()),
    };
    let check = match output {
        Ok(Ok(output)) => {
            let exit = output.status.code();
            let passed = exit == Some(0);
            VerifyCheck {
                cmd: command.to_string(),
                exit,
                tail: (!passed).then(|| tail_lines(&output.stdout, VERIFY_TAIL_LINES)),
            }
        }
        Ok(Err(error)) => failed(format!("failed to wait: {error}")),
        Err(_) => failed(format!("timed out after {}s", timeout.as_secs())),
    };
    if check.exit.is_some() {
        guard.disarm();
    }
    check
}

fn tail_lines(output: &[u8], lines: usize) -> String {
    let text = String::from_utf8_lossy(output);
    let all: Vec<&str> = text.trim_end().lines().collect();
    let start = all.len().saturating_sub(lines);
    crate::redact::redact(&all[start..].join("\n")).into_owned()
}

/// Split a trailing `BLOCKER: <question>` line off the agent's final message.
pub(crate) fn split_blocker(output: &str) -> (String, Option<String>) {
    let mut lines: Vec<&str> = output.trim_end().lines().collect();
    let Some(index) = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .filter(|index| starts_with_blocker(lines[*index]))
    else {
        return (output.to_string(), None);
    };
    let question = lines[index]
        .trim()
        .trim_start_matches('`')
        .trim_end_matches('`')
        .get(BLOCKER_PREFIX.len()..)
        .unwrap_or_default()
        .trim()
        .to_string();
    lines.remove(index);
    let rest = lines.join("\n").trim_end().to_string();
    let none = question.is_empty()
        || matches!(
            question.to_ascii_lowercase().as_str(),
            "none" | "null" | "n/a" | "-"
        );
    (rest, (!none).then_some(question))
}

fn starts_with_blocker(line: &str) -> bool {
    line.trim()
        .trim_start_matches('`')
        .get(..BLOCKER_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(BLOCKER_PREFIX))
}

/// The templated tail of the final message, capped to `max_chars`.
pub(crate) fn compact_summary(output: &str, max_chars: Option<usize>) -> String {
    let start = output
        .match_indices(TEMPLATE_HEADINGS[0])
        .map(|(index, _)| index)
        .filter(|index| *index == 0 || output[..*index].ends_with('\n'))
        .last()
        .unwrap_or(0);
    let summary = output[start..].trim();
    match max_chars {
        Some(max) if summary.chars().count() > max => {
            let mut capped: String = summary.chars().take(max.saturating_sub(1)).collect();
            capped.push('…');
            capped
        }
        _ => summary.to_string(),
    }
}

/// Fold the managed checks into the headless status.
pub(crate) fn adjust_status(
    status: HeadlessStatus,
    options: &ManagedRunOptions,
    checks: &ManagedChecks,
    blocker: Option<&str>,
) -> HeadlessStatus {
    if blocker.is_some() && options.blocker_exit {
        return HeadlessStatus::Blocked;
    }
    match status {
        HeadlessStatus::Completed | HeadlessStatus::Unverified if !checks.passed() => {
            HeadlessStatus::Failed
        }
        // The caller's own checks are the verification evidence.
        HeadlessStatus::Unverified if !options.verify.is_empty() => HeadlessStatus::Completed,
        other => other,
    }
}

/// Brief status and process exit code for an adjusted headless status.
pub(crate) fn brief_status(
    status: HeadlessStatus,
    options: &ManagedRunOptions,
    blocker: Option<&str>,
) -> (BriefStatus, i32) {
    if blocker.is_some() && options.blocker_exit {
        return (BriefStatus::Blocked, BLOCKER_EXIT_CODE);
    }
    let brief = match status {
        HeadlessStatus::Completed => BriefStatus::Succeeded,
        HeadlessStatus::BudgetExhausted | HeadlessStatus::TimedOut => BriefStatus::BudgetExhausted,
        HeadlessStatus::Unverified
        | HeadlessStatus::Blocked
        | HeadlessStatus::Failed
        | HeadlessStatus::Interrupted
        | HeadlessStatus::Terminated => BriefStatus::Failed,
    };
    (brief, status.exit_code())
}

/// Where the run's changes live, for the brief report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BriefWorkspace {
    pub recovery_id: Option<String>,
    pub worktree: Option<String>,
    pub base_commit: Option<String>,
    pub changed_files: Vec<ChangedFile>,
}

impl BriefWorkspace {
    /// Describe an isolated run from its finalized recovery point, or a
    /// non-isolated run from the working tree against `HEAD`.
    pub(crate) async fn collect(recovery: Option<&RecoveryWorkspace>, project_root: &Path) -> Self {
        if let Some(workspace) = recovery {
            let summary = workspace.diff_summary().await.ok();
            return Self {
                recovery_id: Some(workspace.id().to_string()),
                worktree: workspace
                    .worktree_path()
                    .map(|path| path.display().to_string()),
                base_commit: summary.as_ref().map(|summary| summary.base_commit.clone()),
                changed_files: summary
                    .map(|summary| summary.changed_files)
                    .unwrap_or_default(),
            };
        }
        let Ok((repository_root, changes)) =
            crate::recovery::working_tree_changes(project_root).await
        else {
            return Self::default();
        };
        let base_commit = crate::recovery::head_commit(&repository_root).await;
        let mut changed_files = if base_commit.is_some() {
            crate::recovery::changed_files_between(&repository_root, "HEAD", None)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        changed_files.extend(
            changes
                .into_iter()
                .filter(|change| change.untracked)
                .map(|change| ChangedFile {
                    path: change.path,
                    added: 0,
                    removed: 0,
                    kind: ChangeKind::Added,
                }),
        );
        Self {
            recovery_id: None,
            worktree: None,
            base_commit,
            changed_files,
        }
    }
}

/// The single stdout object of `--report brief`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BriefReport {
    pub schema_version: u32,
    pub status: BriefStatus,
    pub exit_code: i32,
    pub session_id: Option<i64>,
    pub recovery_id: Option<String>,
    pub worktree: Option<String>,
    pub base_commit: Option<String>,
    pub changed_files: Vec<ChangedFile>,
    pub verification: Vec<VerifyCheck>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scope_violations: Vec<String>,
    pub summary: String,
    pub blocker: Option<String>,
    pub cost_micros: Option<u64>,
}

/// What the sink captured from a finished run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManagedCapture {
    pub session_id: i64,
    pub cost_micros: Option<u64>,
    pub outcome: ManagedOutcome,
}

impl BriefReport {
    pub(crate) fn from_capture(capture: ManagedCapture, workspace: BriefWorkspace) -> Self {
        let ManagedCapture {
            session_id,
            cost_micros,
            outcome,
        } = capture;
        Self {
            schema_version: BRIEF_SCHEMA_VERSION,
            status: outcome.status,
            exit_code: outcome.exit_code,
            session_id: Some(session_id),
            recovery_id: workspace.recovery_id,
            worktree: workspace.worktree,
            base_commit: workspace.base_commit,
            changed_files: workspace.changed_files,
            verification: outcome.verification,
            scope_violations: outcome.scope_violations,
            summary: outcome.summary,
            blocker: outcome.blocker,
            cost_micros,
        }
    }

    /// A report for a run that failed before producing a final output.
    /// A slash command: it starts no session and changes no files.
    pub(super) fn from_command(
        report: &super::command::CommandReport,
        max_chars: Option<usize>,
    ) -> Self {
        let mut brief = Self::fatal(
            &report.text(),
            report.exit_code,
            max_chars,
            BriefWorkspace::default(),
        );
        if report.exit_code == 0 {
            brief.status = BriefStatus::Succeeded;
        }
        brief.session_id = report.session_id;
        brief
    }

    pub(crate) fn fatal(
        error: &str,
        exit_code: i32,
        max_chars: Option<usize>,
        workspace: BriefWorkspace,
    ) -> Self {
        Self {
            schema_version: BRIEF_SCHEMA_VERSION,
            status: BriefStatus::Failed,
            exit_code,
            session_id: None,
            recovery_id: workspace.recovery_id,
            worktree: workspace.worktree,
            base_commit: workspace.base_commit,
            changed_files: workspace.changed_files,
            verification: Vec::new(),
            scope_violations: Vec::new(),
            summary: compact_summary(&crate::redact::redact(error), max_chars),
            blocker: None,
            cost_micros: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> ManagedRunOptions {
        ManagedRunOptions {
            report: ReportMode::Brief,
            blocker_exit: true,
            verify: vec!["true".into()],
            ..ManagedRunOptions::default()
        }
    }

    #[test]
    fn blocker_line_is_split_from_the_summary() {
        let (rest, blocker) =
            split_blocker("Done: none\nOpen questions: one\nBLOCKER: Keep the v1 API?\n");
        assert_eq!(rest, "Done: none\nOpen questions: one");
        assert_eq!(blocker.as_deref(), Some("Keep the v1 API?"));

        let (_, blocker) = split_blocker("Done: all\n`blocker: none`");
        assert_eq!(blocker, None);
        let (rest, blocker) = split_blocker("BLOCKER: earlier\nDone: all");
        assert_eq!(blocker, None, "only a trailing line counts");
        assert!(rest.contains("BLOCKER"));
    }

    #[test]
    fn summary_keeps_the_last_template_and_caps_chars() {
        let output = "I looked around.\nDone: removed importer\nNot done: none";
        assert_eq!(
            compact_summary(output, None),
            "Done: removed importer\nNot done: none"
        );
        let capped = compact_summary(output, Some(10));
        assert_eq!(capped.chars().count(), 10);
        assert!(capped.ends_with('…'));
        assert_eq!(compact_summary("no template", None), "no template");
    }

    #[test]
    fn status_folding_follows_checks_and_blocker() {
        let options = options();
        let failing = ManagedChecks {
            verification: vec![VerifyCheck {
                cmd: "cargo check".into(),
                exit: Some(101),
                tail: Some("error".into()),
            }],
            scope_violations: Vec::new(),
        };
        let passing = ManagedChecks {
            verification: vec![VerifyCheck {
                cmd: "cargo check".into(),
                exit: Some(0),
                tail: None,
            }],
            scope_violations: Vec::new(),
        };
        assert_eq!(
            adjust_status(HeadlessStatus::Completed, &options, &failing, None),
            HeadlessStatus::Failed
        );
        assert_eq!(
            adjust_status(HeadlessStatus::Unverified, &options, &passing, None),
            HeadlessStatus::Completed
        );
        assert_eq!(
            adjust_status(HeadlessStatus::Completed, &options, &passing, Some("?")),
            HeadlessStatus::Blocked
        );
        assert_eq!(
            brief_status(HeadlessStatus::Blocked, &options, Some("?")),
            (BriefStatus::Blocked, BLOCKER_EXIT_CODE)
        );
        assert_eq!(
            brief_status(HeadlessStatus::TimedOut, &options, None),
            (BriefStatus::BudgetExhausted, 124)
        );
        assert_eq!(
            brief_status(HeadlessStatus::Completed, &options, None),
            (BriefStatus::Succeeded, 0)
        );
    }

    #[test]
    fn retry_prompt_carries_failing_tails_and_scope_violations() {
        let checks = ManagedChecks {
            verification: vec![
                VerifyCheck {
                    cmd: "ok".into(),
                    exit: Some(0),
                    tail: None,
                },
                VerifyCheck {
                    cmd: "cargo test".into(),
                    exit: Some(101),
                    tail: Some("test a ... FAILED".into()),
                },
            ],
            scope_violations: vec!["README.md".into()],
        };
        let prompt = checks.retry_prompt(1, 2);
        assert!(prompt.contains("`cargo test` exited 101"));
        assert!(prompt.contains("test a ... FAILED"));
        assert!(prompt.contains("README.md"));
        assert!(!prompt.contains("`ok`"));
        assert!(checks.failure_detail().is_some());
    }

    #[test]
    fn contract_mentions_each_requested_guarantee() {
        let mut options = options();
        options.scope = vec!["src/import/**".into()];
        let contract = options.system_prompt_contract().expect("active");
        assert!(contract.contains("`src/import/**`"));
        assert!(contract.contains("BLOCKER:"));
        assert!(contract.contains("Deviations from brief:"));
        assert!(contract.contains("`true`"));
        assert!(
            ManagedRunOptions::default()
                .system_prompt_contract()
                .is_none()
        );
    }

    #[tokio::test]
    async fn verify_commands_report_exit_and_tail_only_on_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cancel = CancellationToken::new();
        let commands = vec![
            "echo fine".to_string(),
            "for i in $(seq 1 30); do echo line$i; done; echo oops >&2; exit 3".to_string(),
        ];
        let checks = run_checks(
            dir.path(),
            &commands,
            None,
            &HashSet::new(),
            Some(Duration::from_secs(30)),
            &cancel,
        )
        .await;
        assert_eq!(checks.verification[0].exit, Some(0));
        assert_eq!(checks.verification[0].tail, None);
        assert_eq!(checks.verification[1].exit, Some(3));
        let tail = checks.verification[1].tail.as_deref().expect("tail");
        assert_eq!(tail.lines().count(), VERIFY_TAIL_LINES);
        assert!(tail.ends_with("oops"), "{tail}");
        assert!(!checks.passed());
    }
}
