//! Observed-state completion evidence shared by TUI and headless surfaces.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::agent::{CompletionGap, UsageTotals};
use crate::diff::{DiffStatus, FileDiff, NetChange};
use crate::output::ToolExecutionStatus;
use crate::run_budget::RunBudgetExhaustion;
use crate::self_review::{SelfReviewDisposition, SelfReviewRunRecord, SelfReviewRunStatus};
use crate::storage::AuthorizationDecisionRecord;
use crate::verification::{
    VerificationRunRecord, VerificationRunStatus, VerificationTerminalReason,
};

const MAX_INTENT_CHARS: usize = 240;
const MAX_RENDERED_FILES: usize = 5;
const FILES_UNCONFIRMED: &str = "Bonsai could not confirm which files the checks covered.";
pub(crate) const PROJECT_CHECK_FAILED: &str = "A project check failed.";

/// Terminal state described by a completion report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionStatus {
    Completed,
    Unverified,
    Blocked,
    Failed,
    Interrupted,
    BudgetExhausted,
}

impl CompletionStatus {
    pub(crate) const fn session_status(self) -> crate::storage::SessionStatus {
        use crate::storage::SessionStatus;
        match self {
            Self::Completed => SessionStatus::Completed,
            Self::Unverified => SessionStatus::Unverified,
            Self::Blocked | Self::Failed => SessionStatus::Failed,
            Self::Interrupted | Self::BudgetExhausted => SessionStatus::Interrupted,
        }
    }

    const fn headline(self) -> &'static str {
        match self {
            Self::Completed => "Completed",
            Self::Unverified => "Unverified",
            Self::Blocked => "Blocked",
            Self::Failed => "Failed",
            Self::Interrupted => "Interrupted",
            Self::BudgetExhausted => "Budget exhausted",
        }
    }

    fn caveat(self, guard: Option<&crate::agent::CompletionGuardTrace>) -> Option<&'static str> {
        match self {
            Self::Completed => None,
            Self::Unverified => Some("Work completed; verification not confirmed."),
            Self::Blocked => guard.and_then(crate::agent::CompletionGuardTrace::blocker_message),
            // Tool errors and check results have their own evidence below.
            Self::Failed => guard.and_then(crate::agent::CompletionGuardTrace::failure_message),
            Self::Interrupted => Some("Run was interrupted; partial work may remain."),
            Self::BudgetExhausted => {
                Some("Run stopped at a configured or provider-enforced limit.")
            }
        }
    }
}

/// Keep wire labels stable and distinguish an unfinished review from a
/// successful review with no findings.
fn review_status(status: SelfReviewRunStatus) -> (&'static str, Option<&'static str>) {
    match status {
        SelfReviewRunStatus::Running => ("in progress", Some("Self-review running.")),
        SelfReviewRunStatus::Succeeded => ("succeeded", None),
        SelfReviewRunStatus::Failed => ("failed", Some("Self-review failed.")),
        SelfReviewRunStatus::TimedOut => ("timed out", Some("Self-review timed out.")),
        SelfReviewRunStatus::Cancelled => ("cancelled", Some("Self-review cancelled.")),
        SelfReviewRunStatus::ParentInterrupted => ("interrupted", Some("Self-review interrupted.")),
    }
}

fn denial_caveat(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("One request was denied.".to_string()),
        _ => Some(format!("{count} requests were denied.")),
    }
}

fn counted_denial_blocker(
    guard: Option<&crate::agent::CompletionGuardTrace>,
    count: usize,
) -> Option<String> {
    let guard = guard.filter(|guard| count > 1 && guard.stopped_on_denial())?;
    let gaps = &guard.attempts.last()?.gaps;
    let advice = if gaps.contains(&crate::agent::CompletionGap::WorkspaceMutationMissing) {
        "No workspace change was confirmed."
    } else {
        "Check whether the task is complete."
    };
    Some(format!("{count} requests were denied. {advice}"))
}

fn finding_noun(count: u32) -> &'static str {
    if count == 1 { "finding" } else { "findings" }
}

fn finding_caveat(review: &SelfReviewRunRecord) -> Option<String> {
    let count = review.findings.total();
    if count == 0 {
        return None;
    }
    let noun = finding_noun(count);
    match review.disposition {
        Some(SelfReviewDisposition::Fixed) => None,
        Some(SelfReviewDisposition::Rebutted) => {
            Some(format!("Bonsai disputed {count} review {noun}."))
        }
        Some(SelfReviewDisposition::NoneNeeded) => Some(format!(
            "Bonsai marked {count} review {noun} as needing no fix."
        )),
        None => Some(format!("No fix recorded for {count} review {noun}.")),
    }
}

/// One file mutation observed from a successful structured diff result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionFileChange {
    pub(crate) path: String,
    pub(crate) status: DiffStatus,
    pub(crate) intent: String,
    pub(crate) added_lines: usize,
    pub(crate) removed_lines: usize,
    /// Full counts could not be recovered from the saved edits.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) net_unavailable: bool,
}

/// Authorization evidence summarized without exposing command arguments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionAuthorization {
    pub(crate) decisions: usize,
    pub(crate) allowed: usize,
    pub(crate) denied: usize,
    pub(crate) user_approved: usize,
    pub(crate) policy_bypasses: usize,
}

/// Cumulative provider usage observed for the resumable session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionUsage {
    pub(crate) prompt_tokens: u64,
    pub(crate) completion_tokens: u64,
    pub(crate) total_tokens: u64,
    pub(crate) cost_micros: Option<u64>,
    pub(crate) session_budget: crate::run_budget::SessionBudgetUsage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) budget_exhaustion: Option<RunBudgetExhaustion>,
}

/// Delivery-time freshness of the verification evidence shown in a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionVerificationFreshness {
    Fresh,
    Stale,
    Skipped,
    Blocked,
}

/// Structured summary for consumers that must not infer freshness from prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionVerificationEvidence {
    pub(crate) freshness: CompletionVerificationFreshness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workspace_binding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Compact terminal recap derived only from tool, verification, review,
/// authorization, and usage evidence Bonsai directly observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionReport {
    pub(crate) status: CompletionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) completion_guard: Option<crate::agent::CompletionGuardTrace>,
    pub(crate) changed_files: Vec<CompletionFileChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification: Option<VerificationRunRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification_evidence: Option<CompletionVerificationEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<SelfReviewRunRecord>,
    pub(crate) authorization: CompletionAuthorization,
    pub(crate) usage: CompletionUsage,
    pub(crate) caveats: Vec<String>,
}

/// Session-level ledgers folded into one terminal report construction.
#[derive(Debug)]
pub(crate) struct CompletionSessionEvidence<'a> {
    pub(crate) completion_guard: Option<crate::agent::CompletionGuardTrace>,
    pub(crate) verification: Option<VerificationRunRecord>,
    pub(crate) review: Option<SelfReviewRunRecord>,
    pub(crate) authorization_decisions: &'a [AuthorizationDecisionRecord],
    pub(crate) usage: UsageTotals,
    pub(crate) session_budget: crate::run_budget::SessionBudgetUsage,
    pub(crate) budget_exhaustion: Option<RunBudgetExhaustion>,
}

/// Whether a check run still speaks for the files as they were delivered.
pub(crate) fn verification_freshness(
    run: &VerificationRunRecord,
) -> CompletionVerificationFreshness {
    let has_fresh_binding = !run.checks.is_empty()
        && run
            .checks
            .iter()
            .all(|check| check.delivered_identity().is_some());
    match run.status {
        VerificationRunStatus::Passed | VerificationRunStatus::Unstable
            if run.observed_final_workspace == Some(true) && has_fresh_binding =>
        {
            CompletionVerificationFreshness::Fresh
        }
        VerificationRunStatus::Stale
        | VerificationRunStatus::Passed
        | VerificationRunStatus::Unstable => CompletionVerificationFreshness::Stale,
        VerificationRunStatus::Blocked => CompletionVerificationFreshness::Blocked,
        VerificationRunStatus::Incomplete
            if run.terminal_reason_kind == Some(VerificationTerminalReason::CommandChainFailed) =>
        {
            CompletionVerificationFreshness::Blocked
        }
        VerificationRunStatus::Incomplete | VerificationRunStatus::Interrupted => {
            CompletionVerificationFreshness::Skipped
        }
        VerificationRunStatus::Running | VerificationRunStatus::Failed => {
            CompletionVerificationFreshness::Blocked
        }
    }
}

fn completion_verification_evidence(
    run: Option<&VerificationRunRecord>,
) -> Option<CompletionVerificationEvidence> {
    let run = run?;
    let workspace_binding = run
        .delivered_workspace_binding
        .as_ref()
        .or_else(|| run.checks.last().and_then(|check| check.binding.as_ref()))
        .and_then(|binding| match binding {
            crate::verification::VerificationBinding::Bound { digest, .. } => {
                Some(digest.chars().take(12).collect())
            }
            crate::verification::VerificationBinding::Blocked { .. } => None,
        });
    Some(CompletionVerificationEvidence {
        freshness: verification_freshness(run),
        workspace_binding,
        reason: run
            .terminal_reason_kind
            .as_ref()
            .map(|reason| reason.label().to_string())
            .or_else(|| run.terminal_reason.clone())
            .or_else(|| {
                run.unconfirmed_fallback()
                    .map(|_| "The fallback can hide the test result.".into())
            }),
    })
}

impl CompletionReport {
    // The guard can stop at an earlier required check while the report
    // stores the latest run. Older reports have no ID linking the two.
    fn clarify_verification_blocker(caveats: &mut [String]) {
        for text in caveats {
            if text == CompletionGap::NOT_RUN_MESSAGE {
                *text = "A required check is blocked. Review the results before retrying.".into();
            }
        }
    }

    /// Keep the recorded guard and checks intact when reading older reports.
    pub(crate) fn from_saved_json(json: &str) -> serde_json::Result<Self> {
        let mut report: Self = serde_json::from_str(json)?;
        if report.status == CompletionStatus::Blocked
            && report.final_files_unconfirmed()
            && report.caveats.iter().any(|text| text == FILES_UNCONFIRMED)
        {
            Self::clarify_verification_blocker(&mut report.caveats);
        }
        Ok(report)
    }

    /// Build a report from canonical evidence captured by the current session.
    pub(crate) fn from_evidence(
        status: CompletionStatus,
        evidence: CompletionEvidenceSnapshot,
        session: CompletionSessionEvidence<'_>,
    ) -> Self {
        let decisions = session
            .authorization_decisions
            .iter()
            .filter(|record| record.created_at_ms >= evidence.started_at_ms);
        let authorization = summarize_authorization(decisions.clone());
        let guard = session.completion_guard.as_ref();
        // The reason for stopping already names every denial of the run.
        let explained = if status == CompletionStatus::Blocked
            && guard.is_some_and(crate::agent::CompletionGuardTrace::stopped_on_denial)
        {
            authorization.denied
        } else {
            0
        };
        let failures = evidence.other_failures(&evidence.refused_calls(decisions));
        let mut caveats = Vec::new();
        if let Some(caveat) = status.caveat(guard) {
            caveats.push(
                counted_denial_blocker(guard, explained).unwrap_or_else(|| caveat.to_string()),
            );
        }
        if failures > 0 {
            // Only an identical retry clears the evidence. A different approach
            // may have succeeded, so describe attempts without claiming the
            // task is still blocked.
            caveats.push(match failures {
                1 if project_check_failed(
                    status,
                    &evidence,
                    session.verification.as_ref(),
                    guard,
                ) =>
                {
                    PROJECT_CHECK_FAILED.to_string()
                }
                1 => "One tool call failed or was interrupted.".to_string(),
                count => format!("{count} tool calls failed or were interrupted."),
            });
        }
        let verification_unresolved = session
            .completion_guard
            .as_ref()
            .and_then(crate::agent::CompletionGuardTrace::verification_is_unresolved)
            .unwrap_or_else(|| {
                status == CompletionStatus::Unverified
                    || evidence
                        .changed_files
                        .iter()
                        .any(|change| crate::agent::is_potential_verification_input(&change.path))
                    || session
                        .verification
                        .as_ref()
                        .is_some_and(|run| !run.checks.is_empty())
            });
        let verification = session
            .verification
            .filter(|run| verification_unresolved || !run.checks.is_empty());
        if verification_unresolved {
            Self::verification_caveats(verification.as_ref(), &evidence, &mut caveats);
        }
        Self::review_caveats(
            session.review.as_ref(),
            authorization.denied - explained,
            &session.session_budget,
            &mut caveats,
        );
        let verification_evidence = completion_verification_evidence(verification.as_ref());
        Self {
            status,
            completion_guard: session.completion_guard,
            changed_files: evidence.changed_files,
            verification,
            verification_evidence,
            review: session.review,
            authorization,
            usage: CompletionUsage {
                prompt_tokens: session.usage.prompt_tokens,
                completion_tokens: session.usage.completion_tokens,
                total_tokens: session
                    .usage
                    .prompt_tokens
                    .saturating_add(session.usage.completion_tokens),
                cost_micros: session.usage.cost_micros,
                session_budget: session.session_budget,
                budget_exhaustion: session.budget_exhaustion,
            },
            caveats,
        }
    }
    fn verification_caveats(
        verification: Option<&VerificationRunRecord>,
        evidence: &CompletionEvidenceSnapshot,
        caveats: &mut Vec<String>,
    ) {
        match verification {
            None if !evidence.changed_files.is_empty() => {
                caveats.push("No verification run observed after file changes.".to_string());
            }
            Some(run) if run.final_files_unconfirmed() => {
                Self::clarify_verification_blocker(caveats);
                if !caveats
                    .iter()
                    .any(|text| text == CompletionGap::UNCONFIRMED_MESSAGE)
                {
                    caveats.push(FILES_UNCONFIRMED.to_string());
                }
            }
            Some(run) if run.left_to_the_user().is_some() => {
                caveats.extend(run.left_to_the_user().map(str::to_owned));
            }
            Some(run) if run.status != VerificationRunStatus::Passed => caveats.push(format!(
                "Latest {} verification is {}.",
                run.kind.label(),
                run.status.label()
            )),
            Some(run) if run.observed_final_workspace != Some(true) => caveats.push(format!(
                "Latest {} verification did not observe the final workspace.",
                run.kind.label()
            )),
            _ => {}
        }
    }
    fn review_caveats(
        review: Option<&SelfReviewRunRecord>,
        denials: usize,
        budget: &crate::run_budget::SessionBudgetUsage,
        caveats: &mut Vec<String>,
    ) {
        if let Some(review) = review {
            if let Some(message) = review_status(review.status).1 {
                caveats.push(message.to_string());
            }
            caveats.extend(finding_caveat(review));
        }
        caveats.extend(denial_caveat(denials));
        if (budget.cost_limit_micros.is_some() || budget.cost_alert_micros.is_some())
            && budget.exact_cost_micros.is_none()
        {
            caveats.push(
                "Exact session cost is unknown, so configured cost safeguards could not be evaluated."
                    .to_string(),
            );
        }
        if (budget.billed_token_limit.is_some() || budget.billed_token_alert.is_some())
            && budget.exact_billed_tokens.is_none()
        {
            caveats.push(
                "Exact billed-token usage is unknown, so configured token safeguards could not be evaluated."
                    .to_string(),
            );
        }
    }

    /// Render a bounded, scan-friendly form for terminal output.
    pub(crate) fn render_compact(&self) -> String {
        let mut lines = self.outcome_lines();
        self.append_verification(&mut lines);
        self.append_usage(&mut lines);
        self.append_budget(&mut lines);
        // The compact summary already includes the verdict and the
        // review, permission and verification rows. Preserve other warnings.
        let findings = self.review.as_ref().and_then(finding_caveat);
        let denials = denial_caveat(self.authorization.denied);
        let counted =
            counted_denial_blocker(self.completion_guard.as_ref(), self.authorization.denied);
        let shown = [
            self.status.caveat(self.completion_guard.as_ref()),
            counted.as_deref(),
            self.review
                .as_ref()
                .and_then(|review| review_status(review.status).1),
            findings.as_deref(),
            denials.as_deref(),
            self.final_files_unconfirmed().then_some(FILES_UNCONFIRMED),
        ];
        let caveats = self
            .caveats
            .iter()
            .map(String::as_str)
            .filter(|text| !shown.contains(&Some(*text)))
            .collect::<Vec<_>>();
        if !caveats.is_empty() {
            lines.push(format!("Caveats · {}", caveats.join(" ")));
        }
        lines.join("\n")
    }
    fn outcome_lines(&self) -> Vec<String> {
        let added = self
            .changed_files
            .iter()
            .map(|change| change.added_lines)
            .sum::<usize>();
        let removed = self
            .changed_files
            .iter()
            .map(|change| change.removed_lines)
            .sum::<usize>();
        let mut outcome = self.status.headline().to_string();
        if !self.changed_files.is_empty() {
            let noun = if self.changed_files.len() == 1 {
                "file"
            } else {
                "files"
            };
            outcome.push_str(&format!(" · {} {noun} changed", self.changed_files.len()));
            if self.changed_files.iter().any(|file| file.net_unavailable) {
                outcome.push_str(" · net unavailable");
            } else if added > 0 || removed > 0 {
                outcome.push_str(&format!(" · +{added} -{removed}"));
            }
        }

        let mut lines = vec![outcome];
        if let Some(guard) = self.completion_guard.as_ref() {
            lines.push(format!("Completion gate · {}", guard.render_compact()));
        }
        if !self.changed_files.is_empty() {
            for change in self.changed_files.iter().take(MAX_RENDERED_FILES) {
                if change.net_unavailable {
                    lines.push(format!("  {} · net unavailable", change.path));
                } else if change.intent.starts_with("File edited successfully: ")
                    || change.intent.starts_with("File successfully written: ")
                {
                    lines.push(format!(
                        "  {}  +{} -{}",
                        change.path, change.added_lines, change.removed_lines
                    ));
                } else {
                    lines.push(format!("  {} · {}", change.path, change.intent));
                }
            }
            if self.changed_files.len() > MAX_RENDERED_FILES {
                lines.push(format!(
                    "  … {} more file(s)",
                    self.changed_files.len() - MAX_RENDERED_FILES
                ));
            }
        }

        lines
    }
    pub(crate) fn final_files_unconfirmed(&self) -> bool {
        self.verification
            .as_ref()
            .is_some_and(VerificationRunRecord::final_files_unconfirmed)
    }

    fn append_verification(&self, lines: &mut Vec<String>) {
        if let Some(run) = self
            .verification
            .as_ref()
            .filter(|run| run.final_files_unconfirmed())
        {
            lines.push(format!(
                "Checks · {0}/{0} passed · final files unverified",
                run.checks.len()
            ));
        } else if let Some(detail) = self
            .verification
            .as_ref()
            .and_then(VerificationRunRecord::unconfirmed_fallback)
        {
            lines.push(detail);
        } else if let Some(run) = self.verification.as_ref() {
            let mut summary = format!(
                "Checks · {} {} · {}/{} passed",
                run.kind.label(),
                run.status.label(),
                run.checks
                    .iter()
                    .filter(|check| check.status
                        == crate::verification::VerificationCheckStatus::Passed)
                    .count(),
                run.checks.len()
            );
            if run.observed_final_workspace != Some(true) {
                summary.push_str(" · final workspace not observed");
            }
            if let Some(evidence) = self.verification_evidence.as_ref() {
                let freshness = match evidence.freshness {
                    CompletionVerificationFreshness::Fresh => "fresh",
                    CompletionVerificationFreshness::Stale => "stale",
                    CompletionVerificationFreshness::Skipped => "skipped",
                    CompletionVerificationFreshness::Blocked => "blocked",
                };
                summary.push_str(&format!(" · {freshness}"));
                if let Some(binding) = evidence.workspace_binding.as_deref() {
                    summary.push_str(&format!(" · workspace {binding}"));
                }
            }
            lines.push(summary);
        }
        if let Some(review) = self.review.as_ref() {
            let (status, _) = review_status(review.status);
            let findings = review.findings.total();
            let mut line = format!("Review · {status}");
            if findings > 0 {
                let decision = match review.disposition {
                    Some(SelfReviewDisposition::Fixed) => "fixed",
                    Some(SelfReviewDisposition::Rebutted) => "disputed",
                    Some(SelfReviewDisposition::NoneNeeded) => "no fix needed",
                    None => "no fix recorded",
                };
                line.push_str(&format!(
                    " · {findings} {} · {decision}",
                    finding_noun(findings)
                ));
            } else if review.status == SelfReviewRunStatus::Succeeded {
                line.push_str(" · no findings");
            }
            lines.push(line);
        }
    }

    fn append_usage(&self, lines: &mut Vec<String>) {
        if self.authorization.decisions > 0 {
            let mut decisions = Vec::new();
            if self.authorization.allowed > 0 {
                decisions.push(format!("{} allowed", self.authorization.allowed));
            }
            if self.authorization.user_approved > 0 {
                decisions.push(format!(
                    "{} user-approved",
                    self.authorization.user_approved
                ));
            }
            if self.authorization.policy_bypasses > 0 {
                decisions.push(format!("{} bypassed", self.authorization.policy_bypasses));
            }
            if self.authorization.denied > 0 {
                decisions.push(format!("{} denied", self.authorization.denied));
            }
            if decisions.is_empty() {
                decisions.push(format!("{} recorded", self.authorization.decisions));
            }
            lines.push(format!("Permissions · {}", decisions.join(" · ")));
        }
        if self.usage.total_tokens > 0 || self.usage.cost_micros.is_some() {
            lines.push(format!(
                "Usage · {} tokens{}",
                format_count(self.usage.total_tokens as u128),
                self.usage
                    .cost_micros
                    .map(|cost| format!(" · ${:.6}", cost as f64 / 1_000_000.0))
                    .unwrap_or_default()
            ));
        }
    }
    fn append_budget(&self, lines: &mut Vec<String>) {
        if let Some(reason) = self.usage.budget_exhaustion {
            lines.push(format!("Budget · exhausted: {reason}"));
        } else if self.usage.session_budget.turn_limit.is_some()
            || self.usage.session_budget.billed_token_limit.is_some()
            || self.usage.session_budget.output_char_limit.is_some()
            || self.usage.session_budget.active_limit_seconds.is_some()
            || self.usage.session_budget.cost_limit_micros.is_some()
        {
            let mut values = Vec::new();
            if let Some(limit) = self.usage.session_budget.billed_token_limit {
                let used = self
                    .usage
                    .session_budget
                    .exact_billed_tokens
                    .map_or_else(|| "unknown".to_string(), |used| used.to_string());
                values.push(format!("billed tokens {used}/{limit}"));
            }
            if self.usage.session_budget.turn_limit.is_some() {
                values.push(format!(
                    "turns {}",
                    format_budget_value(
                        self.usage.session_budget.turns,
                        self.usage.session_budget.turn_limit
                    )
                ));
            }
            if self.usage.session_budget.output_char_limit.is_some() {
                values.push(format!(
                    "output {}",
                    format_budget_value(
                        self.usage.session_budget.output_chars,
                        self.usage.session_budget.output_char_limit
                    )
                ));
            }
            if let Some(limit_seconds) = self.usage.session_budget.active_limit_seconds {
                // The budget is charged on one named clock, and under the default
                // policy that clock is not wall time. Naming it plus the waiting
                // share is what separates a long run from an expensive one.
                values.push(format!(
                    "{} {}/{}s",
                    self.usage.session_budget.clock_label(),
                    self.usage.session_budget.active_run_ms / 1_000,
                    limit_seconds
                ));
                if self.usage.session_budget.waiting_ms > 0 {
                    values.push(format!(
                        "waiting {}s",
                        self.usage.session_budget.waiting_ms / 1_000
                    ));
                }
            }
            if let Some(limit_micros) = self.usage.session_budget.cost_limit_micros {
                let used = self
                    .usage
                    .session_budget
                    .exact_cost_micros
                    .map(|micros| format!("${:.6}", micros as f64 / 1_000_000.0))
                    .unwrap_or_else(|| "n/a".to_string());
                values.push(format!(
                    "cost {used}/${:.6}",
                    limit_micros as f64 / 1_000_000.0
                ));
            }
            lines.push(format!("Budget · session {}", values.join(" · ")));
        }
        let alerts = self.usage.session_budget.alert_states();
        if !alerts.is_empty() {
            let values = alerts
                .into_iter()
                .map(format_session_alert)
                .collect::<Vec<_>>();
            lines.push(format!("Alerts · session {}", values.join(" · ")));
        }
    }
}

fn format_session_alert(alert: crate::run_budget::SessionBudgetAlertState) -> String {
    use crate::run_budget::SessionBudgetAlertState;
    let state = if alert.is_reached() {
        "reached"
    } else {
        "next"
    };
    match alert {
        SessionBudgetAlertState::BilledTokens {
            used_tokens,
            threshold_tokens,
        } => format!(
            "billed tokens {}/{} ({state})",
            used_tokens.map_or_else(|| "unknown".to_string(), |used| used.to_string()),
            threshold_tokens
        ),
        SessionBudgetAlertState::ProviderTurns {
            used_turns,
            threshold_turns,
        } => format!("turns {used_turns}/{threshold_turns} ({state})"),
        SessionBudgetAlertState::ActiveTime {
            used_ms,
            threshold_seconds,
        } => format!("active {}s/{threshold_seconds}s ({state})", used_ms / 1_000),
        SessionBudgetAlertState::Cost {
            used_micros,
            threshold_micros,
        } => format!(
            "cost {}/${:.6} ({state})",
            used_micros.map_or_else(
                || "unknown".to_string(),
                |used| format!("${:.6}", used as f64 / 1_000_000.0)
            ),
            threshold_micros as f64 / 1_000_000.0
        ),
    }
}

/// An optional check can reveal a problem in the project while answering
/// a question. So can a check that Bonsai ran on its own after an edit: it may
/// have failed before that edit too. Keep the failure in the report, separate
/// from the task result.
fn project_check_failed(
    status: CompletionStatus,
    evidence: &CompletionEvidenceSnapshot,
    verification: Option<&VerificationRunRecord>,
    guard: Option<&crate::agent::CompletionGuardTrace>,
) -> bool {
    let answers_a_question = status == CompletionStatus::Completed
        && evidence.changed_files.is_empty()
        && guard.is_some_and(crate::agent::CompletionGuardTrace::accepted_read_only_answer);
    verification.is_some_and(|run| {
        (run.unasked || answers_a_question)
            && run.status == VerificationRunStatus::Failed
            && run
                .checks
                .iter()
                .any(|check| check.status == crate::verification::VerificationCheckStatus::Failed)
    })
}

/// Promote a nominally completed run to failed only on strong evidence: a
/// detected tool-call loop (the same invocation failing repeatedly) or a
/// verification run that actually failed. Non-completion terminal states
/// retain their more specific interruption or budget status.
///
/// DELIBERATE POLICY (do not re-tighten): ordinary one-off tool failures the
/// model recovers from by adapting — a failed `cargo fmt` fixed by editing the
/// file, a rejected patch retried through `edit`, one of bonsai's own
/// protective guards bouncing a call — previously counted as
/// `unresolved_tool_failure` because "resolved" required the *exact same*
/// invocation to be retried verbatim, which adaptive recovery almost never
/// does. That marked healthy sessions failed (observed live: all todos and
/// verification green, 105/116 calls succeeded, still `failed`) and, in phased
/// runs, cascaded into halting the plan without marking the finished phase
/// done. Tool noise now stays a report caveat; only loops and genuinely failed
/// verification demote the run. A failed check-and-diff command is a
/// known failure even when we cannot attribute its exit to either step.
pub(crate) fn classify_completion_status(
    status: CompletionStatus,
    evidence: &CompletionEvidenceSnapshot,
    verification: Option<&VerificationRunRecord>,
    guard: Option<&crate::agent::CompletionGuardTrace>,
) -> CompletionStatus {
    if !matches!(
        status,
        CompletionStatus::Completed | CompletionStatus::Unverified
    ) {
        return status;
    }
    let verification_failed = verification.is_some_and(|run| {
        run.status == VerificationRunStatus::Failed
            || (run.status == VerificationRunStatus::Incomplete
                && run.terminal_reason_kind == Some(VerificationTerminalReason::CommandChainFailed))
    });
    if evidence.repeated_tool_failure
        || (verification_failed && !project_check_failed(status, evidence, verification, guard))
    {
        CompletionStatus::Failed
    } else {
        status
    }
}

/// How many times one *identical* tool invocation (same tool, same normalized
/// arguments) must fail, without an intervening success of that invocation,
/// before the run is treated as looping rather than merely noisy. Distinct
/// adaptive failures — a failed command the model recovers from by editing a
/// file or trying a different command — never reach this threshold because
/// each variant is its own key.
const REPEATED_TOOL_FAILURE_LOOP_THRESHOLD: usize = 3;

/// Run-local evidence captured synchronously from output events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CompletionEvidenceSnapshot {
    pub(crate) changed_files: Vec<CompletionFileChange>,
    pub(crate) unresolved_tool_failure: bool,
    /// The calls behind `unresolved_tool_failure`.
    pub(crate) unresolved_calls: BTreeSet<String>,
    /// A single identical invocation failed [`REPEATED_TOOL_FAILURE_LOOP_THRESHOLD`]+
    /// times in a row — the detected-loop signal that (unlike ordinary tool
    /// noise) still fails a nominally completed run.
    pub(crate) repeated_tool_failure: bool,
    pub(crate) failed_tool_attempts: usize,
    /// Started calls that failed with an explicit negative permission response.
    pub(crate) denied_calls: BTreeSet<String>,
    pub(crate) started_at_ms: i64,
}

impl CompletionEvidenceSnapshot {
    /// The failed calls whose only cause is a refusal. Each needs exactly one
    /// audited decision, a denial. Missing evidence, duplicate records or
    /// another outcome for the same ID leave the call among the failures.
    fn refused_calls<'a>(
        &self,
        decisions: impl Iterator<Item = &'a AuthorizationDecisionRecord>,
    ) -> BTreeSet<&str> {
        let mut audited = BTreeMap::<&str, bool>::new();
        for record in decisions {
            let Some(id) = record
                .tool_call_id
                .as_ref()
                .and_then(|id| self.denied_calls.get(id))
            else {
                continue;
            };
            audited
                .entry(id)
                .and_modify(|only| *only = false)
                .or_insert(record.decision == "deny");
        }
        audited.retain(|_, only| *only);
        audited.into_keys().collect()
    }

    /// Failed attempts left to report once `refused` ones are set aside.
    fn other_failures(&self, refused: &BTreeSet<&str>) -> usize {
        let only_refusals = !self.unresolved_calls.is_empty()
            && self
                .unresolved_calls
                .iter()
                .all(|id| refused.contains(id.as_str()));
        if !self.unresolved_tool_failure || only_refusals {
            return 0;
        }
        self.failed_tool_attempts
            .saturating_sub(refused.len())
            .max(1)
    }
}

#[derive(Debug, Default)]
struct CompletionEvidenceState {
    changed_files: BTreeMap<String, CompletionFileChange>,
    changes: BTreeMap<String, NetChange>,
    active_tools: HashMap<String, ActiveToolInvocation>,
    latest_tool_outcomes: BTreeMap<ToolInvocationKey, ToolInvocationOutcome>,
    /// Consecutive-failure streak per identical invocation key; a success of
    /// that key resets its streak (the loop was broken).
    failure_streaks: BTreeMap<ToolInvocationKey, usize>,
    next_tool_sequence: u64,
    failed_tool_attempts: usize,
    denied_calls: BTreeSet<String>,
    started_at_ms: i64,
}

impl CompletionEvidenceState {
    fn add_diff(&mut self, diff: &FileDiff, intent: &str) {
        let intent = compact_intent(intent);
        for file in diff.files() {
            let path = crate::redact::redact(&file.path).into_owned();
            let change = self.changes.entry(path.clone()).or_default();
            change.push(file);
            let entry =
                self.changed_files
                    .entry(path.clone())
                    .or_insert_with(|| CompletionFileChange {
                        path,
                        status: file.status,
                        intent: intent.clone(),
                        added_lines: 0,
                        removed_lines: 0,
                        net_unavailable: false,
                    });
            entry.status = file.status;
            entry.intent.clone_from(&intent);
            entry.net_unavailable = change.stats().is_none();
            let stats = change.stats().unwrap_or_default();
            entry.added_lines = stats.added;
            entry.removed_lines = stats.removed;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ToolInvocationKey {
    name: String,
    arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveToolInvocation {
    key: ToolInvocationKey,
    sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolInvocationOutcome {
    call: String,
    sequence: u64,
    status: ToolExecutionStatus,
}

/// Thread-safe collector shared with an output sink and its presentation loop.
#[derive(Debug, Clone, Default)]
pub(crate) struct CompletionEvidenceCollector {
    inner: Arc<Mutex<CompletionEvidenceState>>,
}

impl CompletionEvidenceCollector {
    /// Clear run-local evidence immediately before dispatching a new agent run.
    pub(crate) fn begin_run(&self) {
        if let Ok(mut state) = self.inner.lock() {
            *state = CompletionEvidenceState {
                started_at_ms: crate::util::time::now_ms(),
                ..CompletionEvidenceState::default()
            };
        }
    }

    /// Register one tool invocation so a later rerun of the same operation can
    /// supersede its earlier terminal outcome.
    pub(crate) fn record_tool_started(&self, id: &str, name: &str, arguments: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let sequence = state.next_tool_sequence;
        state.next_tool_sequence = state.next_tool_sequence.saturating_add(1);
        state.active_tools.insert(
            id.to_string(),
            ActiveToolInvocation {
                key: ToolInvocationKey {
                    name: name.to_string(),
                    arguments: normalized_tool_arguments(name, arguments),
                },
                sequence,
            },
        );
    }

    /// Legacy previews do not attest to a permission decision.
    pub(crate) fn record_tool_result(
        &self,
        id: &str,
        result: &str,
        status: ToolExecutionStatus,
        diff: Option<&FileDiff>,
    ) {
        self.record_result(id, result, status, diff, None);
    }

    /// A declined escalation can follow an actual command failure.
    /// Keep structured outcomes and observed changes distinct from refusals.
    pub(crate) fn record_tool_report(&self, id: &str, result: &crate::protocol::ToolResult) {
        let denial = result.denied_request_id.filter(|_| {
            result.changes.is_none()
                && matches!(
                    result.content,
                    crate::protocol::ToolResultContent::Content { .. }
                )
        });
        self.record_result(id, &result.preview, result.status, result.diff(), denial);
    }

    fn record_result(
        &self,
        id: &str,
        result: &str,
        status: ToolExecutionStatus,
        diff: Option<&FileDiff>,
        denied_request_id: Option<u64>,
    ) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let started = state.active_tools.remove(id);
        if started.is_some()
            && !id.is_empty()
            && status == ToolExecutionStatus::Failed
            && denied_request_id.is_some()
        {
            state.denied_calls.insert(id.to_owned());
        }
        let invocation = started.unwrap_or_else(|| {
            let sequence = state.next_tool_sequence;
            state.next_tool_sequence = state.next_tool_sequence.saturating_add(1);
            ActiveToolInvocation {
                key: ToolInvocationKey {
                    name: "unknown".to_string(),
                    arguments: id.to_string(),
                },
                sequence,
            }
        });
        if status.is_success() || status.is_failure() {
            if status.is_failure() {
                state.failed_tool_attempts = state.failed_tool_attempts.saturating_add(1);
                let streak = state
                    .failure_streaks
                    .entry(invocation.key.clone())
                    .or_insert(0);
                *streak = streak.saturating_add(1);
            } else {
                // A success of the same invocation breaks its failure loop.
                state.failure_streaks.remove(&invocation.key);
            }
            let outcome = ToolInvocationOutcome {
                call: id.to_owned(),
                sequence: invocation.sequence,
                status,
            };
            match state.latest_tool_outcomes.get_mut(&invocation.key) {
                Some(current) if current.sequence <= outcome.sequence => *current = outcome,
                None => {
                    state.latest_tool_outcomes.insert(invocation.key, outcome);
                }
                Some(_) => {}
            }
        }
        if !status.is_success() {
            return;
        }
        let Some(diff) = diff else {
            return;
        };
        state.add_diff(diff, result);
    }

    /// Count what a shell command changed, whether or not it succeeded.
    pub(crate) fn record_command_changes(&self, diff: &FileDiff) {
        if let Ok(mut state) = self.inner.lock() {
            state.add_diff(diff, "changed by a shell command");
        }
    }

    /// Record paths observed by a workspace snapshot when no structured diff
    /// was available (for example, a shell command that rewrote files).
    pub(crate) fn record_workspace_changes(&self, paths: &[String], intent: &str) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        let intent = compact_intent(intent);
        for path in paths {
            let path = crate::redact::redact(path).into_owned();
            state
                .changed_files
                .entry(path.clone())
                .or_insert_with(|| CompletionFileChange {
                    path,
                    status: DiffStatus::Modified,
                    intent: intent.clone(),
                    added_lines: 0,
                    removed_lines: 0,
                    net_unavailable: true,
                });
        }
    }

    /// Snapshot current run evidence without clearing it.
    pub(crate) fn snapshot(&self) -> CompletionEvidenceSnapshot {
        self.inner
            .lock()
            .map(|state| CompletionEvidenceSnapshot {
                changed_files: state.changed_files.values().cloned().collect(),
                unresolved_tool_failure: state
                    .latest_tool_outcomes
                    .values()
                    .any(|outcome| outcome.status.is_failure()),
                unresolved_calls: state
                    .latest_tool_outcomes
                    .values()
                    .filter(|outcome| outcome.status.is_failure())
                    .map(|outcome| outcome.call.clone())
                    .collect(),
                repeated_tool_failure: state
                    .failure_streaks
                    .values()
                    .any(|streak| *streak >= REPEATED_TOOL_FAILURE_LOOP_THRESHOLD),
                failed_tool_attempts: state.failed_tool_attempts,
                denied_calls: state.denied_calls.clone(),
                started_at_ms: state.started_at_ms,
            })
            .unwrap_or_else(|_| CompletionEvidenceSnapshot {
                changed_files: Vec::new(),
                unresolved_tool_failure: true,
                unresolved_calls: BTreeSet::new(),
                repeated_tool_failure: true,
                failed_tool_attempts: 1,
                denied_calls: BTreeSet::new(),
                started_at_ms: crate::util::time::now_ms(),
            })
    }
}

fn normalized_tool_arguments(name: &str, arguments: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return arguments.trim().to_string();
    };
    if name == "bash"
        && let Some(command) = value.get("command").and_then(serde_json::Value::as_str)
    {
        return command.to_string();
    }
    serde_json::to_string(&value).unwrap_or_else(|_| arguments.trim().to_string())
}

fn compact_intent(result: &str) -> String {
    let result = result
        .split_once(crate::tool::POST_EDIT_EXCERPT_HEADING)
        .map_or(result, |(summary, _)| summary);
    let redacted = crate::redact::redact(result);
    let normalized = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut compact = normalized
        .chars()
        .take(MAX_INTENT_CHARS)
        .collect::<String>();
    if normalized.chars().count() > MAX_INTENT_CHARS {
        compact.push('…');
    }
    if compact.is_empty() {
        "file updated".to_string()
    } else {
        compact
    }
}

fn format_budget_value(used: usize, limit: Option<usize>) -> String {
    limit.map_or_else(|| "off".to_string(), |limit| format!("{used}/{limit}"))
}

fn format_count(value: u128) -> String {
    let digits = value.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}

fn summarize_authorization<'a>(
    decisions: impl IntoIterator<Item = &'a AuthorizationDecisionRecord>,
) -> CompletionAuthorization {
    let mut summary = CompletionAuthorization::default();
    for record in decisions {
        summary.decisions = summary.decisions.saturating_add(1);
        match record.decision.as_str() {
            "allow" => summary.allowed = summary.allowed.saturating_add(1),
            "deny" => summary.denied = summary.denied.saturating_add(1),
            _ => {}
        }
        if record.reason.starts_with("user allowed") {
            summary.user_approved = summary.user_approved.saturating_add(1);
        }
        if record.reason == "yolo bypass" {
            summary.policy_bypasses = summary.policy_bypasses.saturating_add(1);
        }
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::build_file_diff;

    #[test]
    fn unverified_report_is_distinct_from_failure_but_does_not_hide_failed_checks() {
        let evidence = CompletionEvidenceSnapshot::default();
        assert_eq!(
            classify_completion_status(CompletionStatus::Unverified, &evidence, None, None),
            CompletionStatus::Unverified
        );
        assert_eq!(CompletionStatus::Unverified.headline(), "Unverified");
        assert_eq!(
            CompletionStatus::Unverified.caveat(None),
            Some("Work completed; verification not confirmed.")
        );
        let looping = CompletionEvidenceSnapshot {
            repeated_tool_failure: true,
            ..evidence
        };
        assert_eq!(
            classify_completion_status(CompletionStatus::Unverified, &looping, None, None),
            CompletionStatus::Failed
        );
    }

    #[test]
    fn edit_intent_omits_the_source_excerpt() {
        let result = format!(
            "Update parser\n\n{}\n  2: code",
            crate::tool::POST_EDIT_EXCERPT_HEADING
        );
        assert_eq!(compact_intent(&result), "Update parser");
    }

    #[test]
    fn collector_merges_repeated_file_changes_and_keeps_latest_intent() {
        let collector = CompletionEvidenceCollector::default();
        collector.record_tool_started("call-1", "edit", r#"{"path":"a.rs","version":1}"#);
        collector.record_tool_result(
            "call-1",
            "create config",
            ToolExecutionStatus::Succeeded,
            Some(&build_file_diff("a.rs".to_string(), None, "one\n")),
        );
        collector.record_tool_started("call-2", "edit", r#"{"path":"a.rs","version":2}"#);
        collector.record_tool_result(
            "call-2",
            "refine config",
            ToolExecutionStatus::Succeeded,
            Some(&build_file_diff("a.rs".to_string(), Some("one\n"), "two\n")),
        );

        let snapshot = collector.snapshot();
        assert_eq!(snapshot.changed_files.len(), 1);
        assert_eq!(snapshot.changed_files[0].intent, "refine config");
        assert_eq!(snapshot.changed_files[0].added_lines, 1);
        assert_eq!(snapshot.changed_files[0].removed_lines, 0);
    }

    #[test]
    fn collector_counts_the_net_change_including_command_edits() {
        let collector = CompletionEvidenceCollector::default();
        for (old, new) in [
            (None, "one\ntwo\n"),
            (Some("one\ntwo\n"), "first\ntwo\n"),
            (Some("first\ntwo\n"), "first\nsecond\n"),
        ] {
            collector.record_command_changes(&build_file_diff("a".into(), old, new));
        }
        let created = &collector.snapshot().changed_files[0];
        assert_eq!((created.added_lines, created.removed_lines), (2, 0));
        collector.begin_run();
        for (old, new) in [("before", "after"), ("after", "before")] {
            collector.record_command_changes(&build_file_diff("a".into(), Some(old), new));
        }
        let restored = &collector.snapshot().changed_files[0];
        assert_eq!((restored.added_lines, restored.removed_lines), (0, 0));
    }

    #[test]
    fn collector_begin_run_clears_previous_terminal_evidence() {
        let collector = CompletionEvidenceCollector::default();
        collector.record_tool_started("call-1", "bash", r#"{"command":"cargo test"}"#);
        collector.record_tool_result("call-1", "failed", ToolExecutionStatus::Failed, None);
        collector.begin_run();

        let snapshot = collector.snapshot();
        assert!(snapshot.changed_files.is_empty());
        assert!(!snapshot.unresolved_tool_failure);
        assert!(snapshot.started_at_ms > 0);
    }

    #[test]
    fn collector_successful_rerun_resolves_same_tool_failure() {
        let collector = CompletionEvidenceCollector::default();
        collector.record_tool_started(
            "call-1",
            "bash",
            r#"{"command":"cargo test","timeout_ms":1000}"#,
        );
        collector.record_tool_result("call-1", "tests failed", ToolExecutionStatus::Failed, None);
        collector.record_tool_started(
            "call-2",
            "bash",
            r#"{"timeout_ms":5000,"command":"cargo test"}"#,
        );
        collector.record_tool_result(
            "call-2",
            "tests passed",
            ToolExecutionStatus::Succeeded,
            None,
        );

        assert!(!collector.snapshot().unresolved_tool_failure);
        assert_eq!(collector.snapshot().failed_tool_attempts, 1);
    }

    #[test]
    fn single_adaptive_tool_failure_keeps_completed_status() {
        // Session 239 regression: a one-off failure the model recovers from by
        // doing something *different* (never retrying the identical call) must
        // not demote a completed, verified run to failed.
        let collector = CompletionEvidenceCollector::default();
        collector.record_tool_started("call-1", "bash", r#"{"command":"cargo fmt --check"}"#);
        collector.record_tool_result("call-1", "fmt errors", ToolExecutionStatus::Failed, None);

        let snapshot = collector.snapshot();
        assert!(snapshot.unresolved_tool_failure, "still surfaces as caveat");
        assert!(!snapshot.repeated_tool_failure);
        assert_eq!(
            classify_completion_status(CompletionStatus::Completed, &snapshot, None, None),
            CompletionStatus::Completed
        );
    }

    #[test]
    fn repeated_identical_tool_failure_is_a_loop_and_fails_the_run() {
        let collector = CompletionEvidenceCollector::default();
        for call in ["call-1", "call-2", "call-3"] {
            collector.record_tool_started(call, "edit", r#"{"path":"a.rs","old_string":"x"}"#);
            collector.record_tool_result(call, "not found", ToolExecutionStatus::Failed, None);
        }

        let snapshot = collector.snapshot();
        assert!(snapshot.repeated_tool_failure);
        assert_eq!(
            classify_completion_status(CompletionStatus::Completed, &snapshot, None, None),
            CompletionStatus::Failed
        );
    }

    #[test]
    fn success_of_the_same_invocation_breaks_the_failure_loop() {
        let collector = CompletionEvidenceCollector::default();
        for call in ["call-1", "call-2"] {
            collector.record_tool_started(call, "bash", r#"{"command":"cargo test"}"#);
            collector.record_tool_result(call, "failed", ToolExecutionStatus::Failed, None);
        }
        collector.record_tool_started("call-3", "bash", r#"{"command":"cargo test"}"#);
        collector.record_tool_result("call-3", "passed", ToolExecutionStatus::Succeeded, None);
        // Two more failures after the success stay below the loop threshold.
        for call in ["call-4", "call-5"] {
            collector.record_tool_started(call, "bash", r#"{"command":"cargo test"}"#);
            collector.record_tool_result(call, "failed", ToolExecutionStatus::Failed, None);
        }

        let snapshot = collector.snapshot();
        assert!(!snapshot.repeated_tool_failure);
        assert_eq!(
            classify_completion_status(CompletionStatus::Completed, &snapshot, None, None),
            CompletionStatus::Completed
        );
    }

    #[test]
    fn only_strictly_failed_verification_demotes_completed() {
        let snapshot = CompletionEvidenceSnapshot::default();
        let run = |status| VerificationRunRecord {
            kind: crate::verification::VerificationKind::Test,
            status,
            checks: Vec::new(),
            started_at_ms: 0,
            finished_at_ms: None,
            observed_final_workspace: Some(true),
            workspace_changes_after_last_check: Vec::new(),
            repair_attempts: 0,
            reasoning_escalations: Vec::new(),
            terminal_reason: None,
            terminal_reason_kind: None,
            unasked: false,
            delivered_workspace_binding: None,
            shared_job_key: None,
        };
        assert_eq!(
            classify_completion_status(
                CompletionStatus::Completed,
                &snapshot,
                Some(&run(VerificationRunStatus::Failed)),
                None,
            ),
            CompletionStatus::Failed
        );
        // These alone are insufficient evidence of a failed command.
        for status in [
            VerificationRunStatus::Incomplete,
            VerificationRunStatus::Blocked,
            VerificationRunStatus::Stale,
            VerificationRunStatus::Unstable,
        ] {
            assert_eq!(
                classify_completion_status(
                    CompletionStatus::Completed,
                    &snapshot,
                    Some(&run(status)),
                    None,
                ),
                CompletionStatus::Completed
            );
        }
    }

    #[test]
    fn verification_evidence_is_structured_without_parsing_prose() {
        let run = VerificationRunRecord {
            kind: crate::verification::VerificationKind::Test,
            status: VerificationRunStatus::Stale,
            checks: Vec::new(),
            started_at_ms: 0,
            finished_at_ms: Some(1),
            observed_final_workspace: Some(false),
            workspace_changes_after_last_check: Vec::new(),
            repair_attempts: 0,
            reasoning_escalations: Vec::new(),
            terminal_reason: Some("arbitrary prose".to_string()),
            terminal_reason_kind: None,
            unasked: false,
            delivered_workspace_binding: None,
            shared_job_key: None,
        };

        let evidence = completion_verification_evidence(Some(&run)).expect("evidence");

        assert_eq!(evidence.freshness, CompletionVerificationFreshness::Stale);
        assert_eq!(evidence.reason.as_deref(), Some("arbitrary prose"));
    }

    #[test]
    fn collector_keeps_snapshot_observed_workspace_changes_without_diff_stats() {
        let collector = CompletionEvidenceCollector::default();
        collector.record_workspace_changes(
            &["Cargo.lock".to_string()],
            "workspace changes observed after bash",
        );

        let snapshot = collector.snapshot();
        assert_eq!(snapshot.changed_files.len(), 1);
        assert_eq!(snapshot.changed_files[0].path, "Cargo.lock");
        assert_eq!(snapshot.changed_files[0].added_lines, 0);
        assert_eq!(snapshot.changed_files[0].removed_lines, 0);
    }

    #[test]
    fn report_names_missing_verification_and_failed_tool_as_caveats() {
        let report = CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot {
                changed_files: vec![CompletionFileChange {
                    path: "src/main.rs".to_string(),
                    status: DiffStatus::Modified,
                    intent: "update entry point".to_string(),
                    added_lines: 1,
                    removed_lines: 0,
                    net_unavailable: false,
                }],
                unresolved_tool_failure: true,
                unresolved_calls: BTreeSet::new(),
                repeated_tool_failure: false,
                failed_tool_attempts: 1,
                denied_calls: BTreeSet::new(),
                started_at_ms: 0,
            },
            CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        );

        assert!(
            report
                .caveats
                .iter()
                .any(|value| value == "One tool call failed or was interrupted.")
        );
        assert!(
            report
                .caveats
                .iter()
                .any(|value| value.contains("No verification"))
        );
        assert!(
            report
                .render_compact()
                .contains("Completed · 1 file changed · +1 -0")
        );
    }

    #[test]
    fn report_omits_the_empty_verification_run_for_a_plain_text_write() {
        let mut verification =
            VerificationRunRecord::running(crate::verification::VerificationKind::Test, &[]);
        verification.status = VerificationRunStatus::Incomplete;
        let report = CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot {
                changed_files: vec![CompletionFileChange {
                    path: "notes.txt".to_string(),
                    status: DiffStatus::Created,
                    intent: "save a reminder".to_string(),
                    added_lines: 1,
                    removed_lines: 0,
                    net_unavailable: false,
                }],
                ..CompletionEvidenceSnapshot::default()
            },
            CompletionSessionEvidence {
                completion_guard: None,
                verification: Some(verification),
                review: None,
                authorization_decisions: &[],
                usage: UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        );
        assert!(report.caveats.is_empty());
        assert!(report.verification.is_none());
    }

    fn review_report(
        status: SelfReviewRunStatus,
        major: u32,
        disposition: Option<SelfReviewDisposition>,
    ) -> CompletionReport {
        let review = SelfReviewRunRecord {
            tool_call_id: Some("self-review-9".to_string()),
            started_at_ms: 9,
            mode: crate::self_review::SelfReviewMode::On,
            scope: crate::self_review::SelfReviewScope::Scoped,
            diff_line_count: 10,
            reviewer_duration_ms: 500,
            reviewer_prompt_tokens: 100,
            reviewer_completion_tokens: 0,
            reviewer_cost_micros: Some(1),
            status,
            result: None,
            findings: crate::self_review::SelfReviewFindingCounts {
                major,
                ..Default::default()
            },
            disposition,
        };
        CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot::default(),
            CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: Some(review),
                authorization_decisions: &[],
                usage: UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        )
    }

    #[test]
    fn report_copy_uses_the_blocked_heading_and_counts_denials_once() {
        assert_eq!(CompletionStatus::Blocked.caveat(None), None);
        let mut notes = Vec::new();
        let budget = crate::run_budget::SessionBudgetUsage::default();
        CompletionReport::review_caveats(None, 0, &budget, &mut notes);
        assert!(notes.is_empty());
        CompletionReport::review_caveats(None, 1, &budget, &mut notes);
        CompletionReport::review_caveats(None, 3, &budget, &mut notes);
        assert_eq!(
            notes,
            ["One request was denied.", "3 requests were denied."]
        );
        let mut report = review_report(SelfReviewRunStatus::Succeeded, 0, None);
        report.authorization.decisions = 3;
        report.authorization.denied = 3;
        report.caveats = vec![notes.pop().unwrap(), "Keep the separate failure.".into()];
        let text = report.render_compact();
        assert_eq!(text.matches("denied").count(), 1);
        assert!(text.contains("Permissions · 3 denied"));
        assert!(text.contains("Caveats · Keep the separate failure."));
    }

    #[test]
    fn report_copy_keeps_review_states_distinct_from_an_empty_success() {
        for (status, line) in [
            (SelfReviewRunStatus::TimedOut, "timed out"),
            (SelfReviewRunStatus::Failed, "failed"),
            (SelfReviewRunStatus::ParentInterrupted, "interrupted"),
            (SelfReviewRunStatus::Cancelled, "cancelled"),
            (SelfReviewRunStatus::Running, "in progress"),
        ] {
            let report = review_report(status, 0, None);
            let text = report.render_compact();
            assert!(text.contains(&format!("Review · {line}")), "{text}");
            assert!(!text.contains("no findings"), "{text}");
            assert!(!text.contains("Caveats ·"), "{text}");
            assert_eq!(report.review.as_ref().unwrap().status, status);
            assert_eq!(report.caveats.len(), 1);
            assert!(!report.caveats[0].contains('_'));
        }
        let timeout = review_report(SelfReviewRunStatus::TimedOut, 0, None);
        assert_eq!(timeout.caveats, ["Self-review timed out."]);
        let complete = review_report(SelfReviewRunStatus::Succeeded, 0, None);
        assert!(
            complete
                .render_compact()
                .contains("Review · succeeded · no findings")
        );
        assert!(complete.caveats.is_empty());
    }

    #[test]
    fn report_copy_distinguishes_unresolved_findings_and_fixes() {
        let run = |n, disposition| review_report(SelfReviewRunStatus::Succeeded, n, disposition);
        let one = run(1, None);
        assert_eq!(one.caveats, ["No fix recorded for 1 review finding."]);
        let two = run(2, Some(SelfReviewDisposition::Rebutted));
        assert_eq!(two.caveats, ["Bonsai disputed 2 review findings."]);
        assert!(two.render_compact().contains("2 findings · disputed"));
        assert!(!two.render_compact().contains("Caveats ·"));
        let none = run(1, Some(SelfReviewDisposition::NoneNeeded));
        assert!(none.render_compact().contains("1 finding · no fix needed"));
        let fixed = run(1, Some(SelfReviewDisposition::Fixed));
        assert!(fixed.caveats.is_empty());
        assert!(fixed.render_compact().contains("1 finding · fixed"));
    }

    #[test]
    fn report_omits_empty_sections_and_duplicate_status_caveat() {
        let report = CompletionReport::from_evidence(
            CompletionStatus::Interrupted,
            CompletionEvidenceSnapshot::default(),
            CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: UsageTotals {
                    prompt_tokens: 67_552,
                    completion_tokens: 2_618,
                    cost_micros: Some(157_717),
                    no_cache_cost_micros: Some(157_717),
                    input_cache: None,
                },
                session_budget: crate::run_budget::SessionBudgetUsage::default(),
                budget_exhaustion: None,
            },
        );

        assert_eq!(
            report.render_compact(),
            "Interrupted\nUsage · 70,170 tokens · $0.157717"
        );
    }

    #[test]
    fn report_renders_cumulative_session_budget_consumption() {
        let report = CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot::default(),
            CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage {
                    turns: 12,
                    turn_limit: Some(100),
                    output_chars: 34_000,
                    output_char_limit: Some(256_000),
                    active_run_ms: 45_000,
                    waiting_ms: 12_000,
                    active_limit_seconds: Some(7_200),
                    exact_cost_micros: Some(1_250_000),
                    cost_limit_micros: Some(5_000_000),
                    ..crate::run_budget::SessionBudgetUsage::default()
                },
                budget_exhaustion: None,
            },
        );

        // The value names the clock it charges and carries the waiting split, so a
        // 45s compute reading is never misread as 45s of wall time.
        assert!(report.render_compact().contains(
            "Budget · session turns 12/100 · output 34000/256000 · active compute 45/7200s · waiting 12s · cost $1.250000/$5.000000"
        ));
    }

    #[test]
    fn report_discloses_when_exact_cost_budget_cannot_be_enforced() {
        let report = CompletionReport::from_evidence(
            CompletionStatus::Completed,
            CompletionEvidenceSnapshot::default(),
            CompletionSessionEvidence {
                completion_guard: None,
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: UsageTotals::default(),
                session_budget: crate::run_budget::SessionBudgetUsage {
                    cost_limit_micros: Some(5_000_000),
                    ..crate::run_budget::SessionBudgetUsage::default()
                },
                budget_exhaustion: None,
            },
        );

        assert!(
            report
                .render_compact()
                .contains("Budget · session cost n/a/$5.000000")
        );
        assert!(report.render_compact().contains(
            "Exact session cost is unknown, so configured cost safeguards could not be evaluated."
        ));
    }
}
