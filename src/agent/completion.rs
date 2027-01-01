//! Structured completion gate for action-oriented agent runs.
//!
//! Model prose is deliberately only a supporting signal here. The terminal
//! decision is derived from todo, mutation, verification, review, and pending
//! runtime state that Bonsai observed itself.

use serde::{Deserialize, Serialize};

use super::verification::workspace::PendingIssue;
use super::*;
use crate::task_intent::{TaskPromptKind, action_directive, normalized_words};

/// Semantic purpose of the current human task.
///
/// This is descriptive evidence for traces and steering merges. It never
/// grants tool authority; permissions and observable completion effects remain
/// separate enforcement boundaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskIntent {
    #[default]
    Informational,
    Diagnosis,
    Review,
    Mutation,
    Verification,
    Monitoring,
}

impl TaskIntent {
    const fn merge(self, other: Self) -> Self {
        if other.precedence() > self.precedence() {
            other
        } else {
            self
        }
    }

    const fn precedence(self) -> u8 {
        match self {
            Self::Informational => 0,
            Self::Diagnosis => 1,
            Self::Review => 2,
            Self::Monitoring => 3,
            Self::Verification => 4,
            Self::Mutation => 5,
        }
    }
}

/// Broad kind of work the current human turn requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionGoalKind {
    Informational,
    Action,
}

/// Observable effect an action task must produce before it may succeed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionEffectRequirement {
    None,
    AnyAction,
    WorkspaceMutation,
    /// A change in the current checkout (or an inspected no-op) and fresh checks.
    IssueResolution,
    PlanMutation,
}

/// Structured contract inferred or explicitly installed for one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskCompletionContract {
    /// What the user is asking Bonsai to accomplish, independent of effects.
    #[serde(default)]
    pub(crate) intent: TaskIntent,
    pub(crate) goal_kind: CompletionGoalKind,
    pub(crate) effect: CompletionEffectRequirement,
    pub(crate) verification_required: bool,
    #[serde(default)]
    bounded_read_only: bool,
}

impl Default for TaskCompletionContract {
    fn default() -> Self {
        Self::informational()
    }
}

impl TaskCompletionContract {
    /// A structured canvas action requires a successful plan mutation tool.
    pub(crate) const fn plan_action() -> Self {
        Self {
            effect: CompletionEffectRequirement::PlanMutation,
            ..Self::action()
        }
    }

    /// What a turn in `mode` can deliver of this request. A plan changes no
    /// files and has nothing to check yet, whatever its goal asks for.
    fn in_mode(mut self, mode: AgentMode) -> Self {
        if mode == AgentMode::Planning {
            self.verification_required = false;
            if matches!(
                self.effect,
                CompletionEffectRequirement::WorkspaceMutation
                    | CompletionEffectRequirement::IssueResolution
            ) {
                self.effect = CompletionEffectRequirement::None;
            }
        }
        self
    }

    pub(crate) const fn informational() -> Self {
        Self {
            intent: TaskIntent::Informational,
            goal_kind: CompletionGoalKind::Informational,
            effect: CompletionEffectRequirement::None,
            verification_required: false,
            bounded_read_only: false,
        }
    }

    pub(crate) const fn issue_work() -> Self {
        Self {
            effect: CompletionEffectRequirement::IssueResolution,
            verification_required: true,
            ..Self::workspace_action()
        }
    }

    fn is_issue(self) -> bool {
        self.effect == CompletionEffectRequirement::IssueResolution
    }

    pub(crate) const fn workspace_action() -> Self {
        Self {
            intent: TaskIntent::Mutation,
            goal_kind: CompletionGoalKind::Action,
            effect: CompletionEffectRequirement::WorkspaceMutation,
            verification_required: false,
            bounded_read_only: false,
        }
    }

    pub(crate) const fn action() -> Self {
        Self {
            intent: TaskIntent::Mutation,
            goal_kind: CompletionGoalKind::Action,
            effect: CompletionEffectRequirement::AnyAction,
            verification_required: false,
            bounded_read_only: false,
        }
    }

    pub(crate) const fn verification_action() -> Self {
        Self {
            intent: TaskIntent::Verification,
            goal_kind: CompletionGoalKind::Action,
            effect: CompletionEffectRequirement::AnyAction,
            verification_required: true,
            bounded_read_only: false,
        }
    }

    fn inferred(prompt: &str) -> Self {
        if let Some(contract) = review_comment_contract(prompt) {
            return contract;
        }
        let clauses = unquoted_prose(prompt)
            .lines()
            .map(normalized_words)
            .collect::<Vec<_>>();
        if clauses.first().is_some_and(|clause| {
            starts_with_command(
                action_directive(clause),
                &["just answer", "only answer", "just reply", "only reply"],
            )
        }) || contains_directive_clause(&clauses, NO_TOOLS_DIRECTIVES)
        {
            return Self::informational();
        }
        let continuation = TaskPromptKind::classify(prompt).is_continuation();
        let explicit_read_only = contains_directive_clause(&clauses, READ_ONLY_DIRECTIVES);
        let workspace_mutation = contains_directive_clause(&clauses, WORKSPACE_MUTATION_DIRECTIVES);
        let mutation = continuation
            || workspace_mutation
            || contains_directive_clause(&clauses, OTHER_MUTATION_DIRECTIVES);
        let verification = clauses
            .iter()
            .any(|clause| directive_matches(clause, names_verification_workflow));
        let generic_action = contains_directive_clause(&clauses, GENERIC_ACTION_DIRECTIVES);
        let monitoring = contains_directive_clause(&clauses, MONITORING_DIRECTIVES);
        let review = contains_directive_clause(&clauses, REVIEW_DIRECTIVES);
        let diagnosis = contains_directive_clause(&clauses, DIAGNOSIS_DIRECTIVES);
        let inspection = contains_directive_clause(&clauses, INSPECTION_DIRECTIVES);

        let explicit_broad_effect = mutation
            || verification
            || generic_action
            || monitoring
            || contains_directive_clause(&clauses, BROAD_EFFECT_DIRECTIVES);

        let intent = if mutation {
            TaskIntent::Mutation
        } else if verification {
            TaskIntent::Verification
        } else if monitoring {
            TaskIntent::Monitoring
        } else if review {
            TaskIntent::Review
        } else if diagnosis || inspection {
            TaskIntent::Diagnosis
        } else if generic_action {
            TaskIntent::Mutation
        } else {
            TaskIntent::Informational
        };
        let inspection_requires_action = (review || diagnosis)
            && !prompt
                .split('`')
                .skip(1)
                .step_by(2)
                .any(|snippet| snippet.split_whitespace().nth(1).is_some());
        let effect = if workspace_mutation {
            CompletionEffectRequirement::WorkspaceMutation
        } else if mutation
            || verification
            || monitoring
            || generic_action
            || inspection_requires_action
        {
            CompletionEffectRequirement::AnyAction
        } else {
            CompletionEffectRequirement::None
        };
        Self {
            intent,
            goal_kind: if effect == CompletionEffectRequirement::None {
                CompletionGoalKind::Informational
            } else {
                CompletionGoalKind::Action
            },
            effect,
            verification_required: verification,
            bounded_read_only: explicit_read_only && !explicit_broad_effect,
        }
    }

    fn merge(self, other: Self) -> Self {
        let effect = match (self.effect, other.effect) {
            (CompletionEffectRequirement::IssueResolution, _)
            | (_, CompletionEffectRequirement::IssueResolution) => {
                CompletionEffectRequirement::IssueResolution
            }
            (CompletionEffectRequirement::WorkspaceMutation, _)
            | (_, CompletionEffectRequirement::WorkspaceMutation) => {
                CompletionEffectRequirement::WorkspaceMutation
            }
            (CompletionEffectRequirement::PlanMutation, _)
            | (_, CompletionEffectRequirement::PlanMutation) => {
                CompletionEffectRequirement::PlanMutation
            }
            (CompletionEffectRequirement::AnyAction, _)
            | (_, CompletionEffectRequirement::AnyAction) => CompletionEffectRequirement::AnyAction,
            _ => CompletionEffectRequirement::None,
        };
        Self {
            intent: self.intent.merge(other.intent),
            goal_kind: if effect == CompletionEffectRequirement::None {
                CompletionGoalKind::Informational
            } else {
                CompletionGoalKind::Action
            },
            effect,
            verification_required: self.verification_required || other.verification_required,
            bounded_read_only: self.bounded_read_only && other.bounded_read_only,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionTodoEvidence {
    pub(crate) pending: usize,
    pub(crate) in_progress: usize,
    pub(crate) completed: usize,
    pub(crate) cancelled: usize,
}

/// Typed disposition of a policy-required check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub(crate) enum CompletionCheckEvidence {
    NotRequired,
    Satisfied,
    Skipped(String),
    Missing,
    Stale,
    Blocked(String),
}

/// Runtime work that must not be silently abandoned by a success result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionPendingEvidence {
    pub(crate) interactions: usize,
    pub(crate) subagents: usize,
    pub(crate) background_tasks: usize,
    pub(crate) terminals: usize,
    pub(crate) external_waits: usize,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Canonical observed state used for one completion decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionDecisionEvidence {
    pub(crate) contract: TaskCompletionContract,
    pub(crate) todos: CompletionTodoEvidence,
    pub(crate) action_observed: bool,
    pub(crate) workspace_mutated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) plan_mutated: bool,
    pub(crate) mutation_declared_unnecessary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) permission_denials: Vec<String>,
    #[serde(default)]
    pub(crate) pending_work_started: bool,
    pub(crate) verification: CompletionCheckEvidence,
    pub(crate) review: CompletionCheckEvidence,
    pub(crate) pending: CompletionPendingEvidence,
}

/// One unmet structured completion condition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum CompletionGap {
    PendingTodos(usize),
    InProgressTodos(usize),
    RequestedActionMissing,
    WorkspaceMutationMissing,
    PlanMutationMissing,
    PermissionDenied(String),
    ApprovalUnavailable,
    VerificationMissing,
    VerificationStale,
    VerificationBlocked(String),
    TestPassUnconfirmed,
    ReviewMissing,
    ReviewStale,
    ReviewBlocked(String),
    InteractionPending(usize),
    SubagentPending(usize),
    BackgroundTaskPending(usize),
    TerminalPending(usize),
    ExternalWaitPending(usize),
    ImplementationStall(usize),
    GoalWorkRemaining,
    GoalCompletionUnconfirmed,
    GoalAnswerMissing,
    /// A `UserPromptSubmit` hook kept the message from the model.
    PromptBlocked,
    /// A `Stop` hook still objected after its last allowed return.
    StopBlocked,
}

impl CompletionGap {
    /// Also used to recognize the generic warning in older saved reports.
    pub(crate) const NOT_RUN_MESSAGE: &str = "Bonsai could not run the required checks.";
    /// The command succeeded but its input files could not be verified.
    pub(crate) const UNCONFIRMED_MESSAGE: &str = "A command succeeded, but Bonsai couldn’t confirm which files it checked. Review the inputs and rerun that command.";

    /// Only attribute a stop to tasks when they are the entire final gap.
    pub(crate) fn open_task_count(gaps: &[Self]) -> Option<usize> {
        let count = gaps.iter().try_fold(0_usize, |sum, gap| match gap {
            Self::PendingTodos(n) | Self::InProgressTodos(n) => sum.checked_add(*n),
            _ => None,
        })?;
        (count > 0).then_some(count)
    }

    /// Keep diagnostic details (including commands and denial subjects) out
    /// of the short status shown in chat.
    pub(crate) fn blocker_message(gaps: &[Self]) -> Option<&'static str> {
        gaps.iter().find_map(|gap| match gap {
            // The guard knows which actions were denied, not whether each
            // was necessary. Only report missing work we actually checked.
            Self::PermissionDenied(_) if gaps.contains(&Self::WorkspaceMutationMissing) => {
                Some("An action was denied. No workspace change was confirmed.")
            }
            Self::PermissionDenied(_) => {
                Some("An action was denied. Check whether the task is complete.")
            }
            Self::ApprovalUnavailable => {
                Some("Permission required. This run cannot ask for approval.")
            }
            Self::VerificationBlocked(reason) if reason == "inconclusive_replay" => {
                Some("A command ran, but its output did not confirm the check passed.")
            }
            Self::VerificationBlocked(reason) if reason == "failed" => {
                Some("A required check failed.")
            }
            Self::VerificationBlocked(reason) if reason == "unstable" => {
                Some("A required check was unstable.")
            }
            Self::VerificationBlocked(reason) if reason == "final_files_unconfirmed" => {
                Some(Self::UNCONFIRMED_MESSAGE)
            }
            Self::VerificationBlocked(_) => Some(Self::NOT_RUN_MESSAGE),
            Self::ReviewBlocked(reason) if reason == "merge_pending" => {
                Some("Delegated changes are awaiting your review.")
            }
            Self::ReviewBlocked(reason) if reason == "merge_status_unavailable" => {
                Some("Bonsai could not check for unapplied delegated changes.")
            }
            Self::ReviewBlocked(_) => Some("Bonsai could not finish the required review."),
            Self::InteractionPending(_) => Some("Bonsai is waiting for your input."),
            Self::SubagentPending(_) => Some("A subagent is still working."),
            Self::BackgroundTaskPending(_) => Some("A background task is still running."),
            Self::TerminalPending(_) => Some("A terminal command is still running."),
            Self::ExternalWaitPending(_) => Some("Bonsai is waiting for an external result."),
            Self::PromptBlocked => Some("A hook stopped your message before the model saw it."),
            Self::StopBlocked => Some("A Stop hook did not accept the answer."),
            _ => None,
        })
    }

    pub(crate) fn unfinished_message(gaps: &[Self]) -> Option<&'static str> {
        if Self::open_task_count(gaps).is_some() {
            return Some("Open tasks prevented completion.");
        }
        // Open tasks and missing checks can accompany a missing action.
        // Explain the action first, even if it wasn't the first gap.
        gaps.iter().find_map(|gap| match gap {
            Self::RequestedActionMissing => Some("Bonsai could not confirm the requested action."),
            Self::WorkspaceMutationMissing => {
                Some("Bonsai could not confirm the requested workspace change.")
            }
            Self::PlanMutationMissing => {
                Some("Bonsai could not confirm the requested plan update.")
            }
            Self::ReviewMissing => Some("Bonsai stopped before completing the required review."),
            Self::ReviewStale => Some("The review predates the latest changes."),
            Self::ImplementationStall(_) => {
                Some("Bonsai stopped after several turns without progress.")
            }
            Self::GoalWorkRemaining => Some("Work remains on the current goal."),
            Self::GoalAnswerMissing => {
                Some("The model repeated its completion claim without a final answer.")
            }
            Self::GoalCompletionUnconfirmed => {
                Some("Bonsai could not confirm the goal was complete.")
            }
            _ => None,
        })
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::PendingTodos(count) => format!("{count} todo(s) pending"),
            Self::InProgressTodos(count) => format!("{count} todo(s) in progress"),
            Self::RequestedActionMissing => "requested action not observed".to_string(),
            Self::WorkspaceMutationMissing => {
                "requested workspace mutation not observed or declared unnecessary".to_string()
            }
            Self::PlanMutationMissing => "requested plan change not observed".to_string(),
            Self::PermissionDenied(subject) => format!("permission denied by user for {subject}"),
            Self::ApprovalUnavailable => {
                "permission required but no one can approve in this run".into()
            }
            Self::VerificationMissing => "required verification is missing".to_string(),
            Self::VerificationStale => "verification is stale".to_string(),
            Self::VerificationBlocked(reason) if reason == "failed" => {
                "a required check failed".to_string()
            }
            Self::VerificationBlocked(reason) => format!("verification blocked: {reason}"),
            Self::TestPassUnconfirmed => "no passing test result for the current files".to_string(),
            Self::ReviewMissing => "required self-review disposition is missing".to_string(),
            Self::ReviewStale => "self-review evidence is stale".to_string(),
            Self::ReviewBlocked(reason) if reason == "merge_pending" => {
                "delegated changes are awaiting review".to_string()
            }
            Self::ReviewBlocked(reason) if reason == "merge_status_unavailable" => {
                "could not check for unapplied delegated changes".to_string()
            }
            Self::ReviewBlocked(reason) => format!("self-review blocked: {reason}"),
            Self::InteractionPending(count) => format!("{count} interaction(s) pending"),
            Self::SubagentPending(count) => format!("{count} subagent(s) running"),
            Self::BackgroundTaskPending(count) => {
                format!("{count} background task group(s) running")
            }
            Self::TerminalPending(count) => format!("{count} terminal group(s) running"),
            Self::ExternalWaitPending(count) => format!("{count} external wait(s) unresolved"),
            Self::ImplementationStall(turns) => {
                format!("implementation stalled after {turns} consecutive tool turns")
            }
            Self::GoalWorkRemaining => "the goal response reports unfinished work".to_string(),
            Self::GoalAnswerMissing => {
                "the model repeated its goal claim without a final answer".to_string()
            }
            Self::GoalCompletionUnconfirmed => {
                "goal completion has not been explicitly claimed".to_string()
            }
            Self::PromptBlocked => "a hook stopped the message".to_string(),
            Self::StopBlocked => "a Stop hook did not accept the answer".to_string(),
        }
    }

    fn is_external_blocker(&self) -> bool {
        matches!(
            self,
            Self::PermissionDenied(_)
                | Self::ApprovalUnavailable
                | Self::VerificationBlocked(_)
                | Self::ReviewBlocked(_)
                | Self::InteractionPending(_)
                | Self::SubagentPending(_)
                | Self::BackgroundTaskPending(_)
                | Self::TerminalPending(_)
                | Self::ExternalWaitPending(_)
                | Self::PromptBlocked
                | Self::StopBlocked
        )
    }
}

pub(crate) fn only_goal_continuation_gaps(gaps: &[CompletionGap]) -> bool {
    !gaps.is_empty()
        && gaps.iter().all(|gap| {
            matches!(
                gap,
                CompletionGap::GoalWorkRemaining
                    | CompletionGap::GoalCompletionUnconfirmed
                    | CompletionGap::GoalAnswerMissing
            )
        })
}

/// Supporting prose signals extracted from the candidate final response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionResponseSignals {
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) claimed_test_pass: bool,
    pub(crate) promises_future_action: bool,
    pub(crate) explicit_blocker: bool,
    pub(crate) explicit_cancellation: bool,
    pub(crate) mutation_unnecessary: bool,
}

/// Typed non-success class returned when the bounded recovery cannot complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionFailureOutcome {
    /// Work has no remaining gaps except missing or stale verification evidence.
    Unverified,
    Blocked,
    Failed,
    Cancelled,
}

/// Explainable terminal rejection from the structured completion guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionGuardFailure {
    pub(crate) outcome: CompletionFailureOutcome,
    pub(crate) gaps: Vec<CompletionGap>,
    pub(crate) detail: String,
}

impl CompletionGuardFailure {
    fn from_gaps(gaps: Vec<CompletionGap>) -> Self {
        let unverified = !gaps.is_empty()
            && gaps.iter().all(|gap| {
                matches!(
                    gap,
                    CompletionGap::VerificationMissing
                        | CompletionGap::VerificationStale
                        | CompletionGap::TestPassUnconfirmed
                )
            });
        let outcome = if unverified {
            CompletionFailureOutcome::Unverified
        } else if gaps.iter().any(CompletionGap::is_external_blocker) {
            CompletionFailureOutcome::Blocked
        } else {
            CompletionFailureOutcome::Failed
        };
        let detail = if gaps.contains(&CompletionGap::ApprovalUnavailable) {
            "Permissions blocked the task. This run cannot ask for approval.".to_string()
        } else if unverified && gaps.contains(&CompletionGap::TestPassUnconfirmed) {
            "The model reported passing tests, but no matching test result confirms that claim."
                .to_string()
        } else if unverified {
            "Work completed; verification not confirmed. Run verification before relying on these changes."
                .to_string()
        } else {
            format!(
                "Completion rejected: {}.",
                gaps.iter()
                    .map(CompletionGap::label)
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        };
        Self {
            outcome,
            gaps,
            detail,
        }
    }

    /// Classify the task blocker from the guard, even when a combined check
    /// was denied before it could produce a verification run.
    pub(crate) fn blocked_by_verification(&self) -> bool {
        match self.outcome {
            CompletionFailureOutcome::Unverified => true,
            CompletionFailureOutcome::Blocked => self.gaps.iter().any(|gap| {
                matches!(
                    gap,
                    CompletionGap::VerificationMissing
                        | CompletionGap::VerificationStale
                        | CompletionGap::VerificationBlocked(_)
                )
            }),
            CompletionFailureOutcome::Cancelled | CompletionFailureOutcome::Failed => false,
        }
    }

    pub(crate) fn compact_detail(&self) -> &str {
        &self.detail
    }

    /// A hook of the user ended the run with `reason`.
    pub(super) fn hook(gap: CompletionGap, reason: &str) -> Self {
        let message = CompletionGap::blocker_message(std::slice::from_ref(&gap))
            .unwrap_or("A hook ended the run.");
        Self {
            outcome: CompletionFailureOutcome::Blocked,
            gaps: vec![gap],
            detail: format!("{message} Reason: {reason}"),
        }
    }

    pub(super) fn implementation_stall(turns: usize, evidence: &str) -> Self {
        Self {
            outcome: CompletionFailureOutcome::Failed,
            gaps: vec![CompletionGap::ImplementationStall(turns)],
            detail: format!(
                "Agent stopped after {turns} consecutive tool turns without durable semantic \
                 progress. The bounded nudge and recovery window were exhausted. Recent evidence: \
                 {evidence}. Partial workspace and conversation state were preserved; steer or \
                 retry this session to resume."
            ),
        }
    }
}

/// One recorded terminal candidate and its observed evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionGuardAttempt {
    pub(crate) ordinal: usize,
    pub(crate) evidence: CompletionDecisionEvidence,
    pub(crate) response_signals: CompletionResponseSignals,
    pub(crate) gaps: Vec<CompletionGap>,
}

/// Final gate disposition retained in completion reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletionGuardDisposition {
    Accepted,
    Continued,
    Unverified,
    Blocked,
    Failed,
    Cancelled,
}

/// Durable, machine-readable explanation of the gate's decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompletionGuardTrace {
    pub(crate) contract: TaskCompletionContract,
    pub(crate) superseded_goals: usize,
    pub(crate) attempts: Vec<CompletionGuardAttempt>,
    pub(crate) disposition: CompletionGuardDisposition,
}

impl CompletionGuardTrace {
    /// Only the human request and the final accepted evidence can establish
    /// that a check was incidental to an answer. A missing edit is not enough.
    pub(crate) fn accepted_read_only_answer(&self) -> bool {
        self.disposition == CompletionGuardDisposition::Accepted
            && self.contract.goal_kind == CompletionGoalKind::Informational
            && !self.contract.verification_required
            && self.attempts.last().is_some_and(|attempt| {
                !attempt.evidence.workspace_mutated
                    && !attempt.evidence.plan_mutated
                    && attempt.evidence.verification == CompletionCheckEvidence::NotRequired
            })
    }

    pub(crate) fn verification_is_unresolved(&self) -> Option<bool> {
        self.attempts.last().map(|attempt| {
            matches!(
                attempt.evidence.verification,
                CompletionCheckEvidence::Missing
                    | CompletionCheckEvidence::Stale
                    | CompletionCheckEvidence::Blocked(_)
            )
        })
    }

    /// Only the last decision explains why this run stopped. Earlier attempts
    /// may have open tasks even when a later attempt resolved them.
    pub(crate) fn failure_message(&self) -> Option<&'static str> {
        if self.disposition != CompletionGuardDisposition::Failed {
            return None;
        }
        CompletionGap::unfinished_message(&self.attempts.last()?.gaps)
    }

    pub(crate) fn blocker_message(&self) -> Option<&'static str> {
        if self.disposition != CompletionGuardDisposition::Blocked {
            return None;
        }
        CompletionGap::blocker_message(&self.attempts.last()?.gaps)
    }

    /// Whether the first blocker presented to the user is a denied action.
    pub(crate) fn stopped_on_denial(&self) -> bool {
        self.disposition == CompletionGuardDisposition::Blocked
            && matches!(
                self.attempts
                    .last()
                    .and_then(|attempt| attempt.gaps.first()),
                Some(CompletionGap::PermissionDenied(_))
            )
    }

    pub(crate) fn stopped_on_unfinished_goal(&self) -> bool {
        self.disposition == CompletionGuardDisposition::Failed
            && self
                .attempts
                .last()
                .is_some_and(|attempt| only_goal_continuation_gaps(&attempt.gaps))
    }

    pub(crate) fn render_compact(&self) -> String {
        let attempts = self.attempts.len();
        let attempt_label = if attempts == 1 { "attempt" } else { "attempts" };
        let disposition = match self.disposition {
            CompletionGuardDisposition::Accepted => "accepted",
            CompletionGuardDisposition::Continued => "continued",
            CompletionGuardDisposition::Unverified => "unverified",
            CompletionGuardDisposition::Blocked => "blocked",
            CompletionGuardDisposition::Failed => "failed",
            CompletionGuardDisposition::Cancelled => "cancelled",
        };
        let final_gaps = self
            .attempts
            .last()
            .map(|attempt| attempt.gaps.as_slice())
            .unwrap_or_default();
        if final_gaps.is_empty() {
            return format!("{disposition} · {attempts} {attempt_label}");
        }
        let detail = final_gaps
            .iter()
            .map(CompletionGap::label)
            .collect::<Vec<_>>()
            .join("; ");
        format!("{disposition} · {attempts} {attempt_label} · unresolved: {detail}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CompletionGuardVerdict {
    Accept,
    Continue { note: String },
    Reject(CompletionGuardFailure),
}

/// How far the request behind the current contract has come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RequestProgress {
    /// No task set the contract in this process, as after a restart. The
    /// default contract says nothing about the latest request.
    #[default]
    Unknown,
    /// The request is running, or its last run was stopped or rejected.
    Open,
    /// A run ended with an accepted answer.
    Answered,
}

#[derive(Debug, Default)]
pub(super) struct CompletionGuardState {
    contract: TaskCompletionContract,
    progress: RequestProgress,
    verification_baseline: usize,
    review_baseline: usize,
    action_observed: bool,
    workspace_mutated: bool,
    /// Only issue tasks pay for a baseline and surviving path comparison.
    issue: Option<IssueEvidence>,
    /// A restored obligation needs no filesystem access until work resumes.
    pending_issue: Option<PendingIssue>,
    /// Subagents finished changes the user has yet to apply.
    changes_await_merge: bool,
    pub(super) plan_mutated: bool,
    permission_denials: Vec<String>,
    /// Refusals that said what to do instead, which the model has yet to read.
    new_redirections: Vec<String>,
    /// The same, once it has replied. A later change answers them.
    heard_redirections: Vec<String>,
    /// Exact invocations refused because prompting was impossible. Keep
    /// fingerprints locally, never the arguments or their file contents.
    pub(super) unavailable_approvals: std::collections::HashSet<blake3::Hash>,
    /// Set only for mutations a configured or observed check can observe.
    verification_relevant_mutation: bool,
    pending_work_started: bool,
    continuation_used: bool,
    pub(super) reply_only_retry: bool,
    goal_progress_revision: u64,
    goal_recovery_checkpoint: Option<u64>,
    goal_stagnant_reports: usize,
    superseded_goals: usize,
    attempts: Vec<CompletionGuardAttempt>,
    disposition: Option<CompletionGuardDisposition>,
}

#[derive(Debug)]
struct IssueEvidence {
    // The path that named this checkout when work started may be a link.
    before: Option<(PathBuf, super::verification::workspace::WorktreeSnapshot)>,
    changed: std::collections::BTreeSet<String>,
    written: std::collections::BTreeMap<String, String>,
    inspected: bool,
}

impl IssueEvidence {
    async fn has_change(&self, agent: &Agent) -> bool {
        if self.changed.is_empty() {
            return false;
        }
        let Some((root, before)) = &self.before else {
            return false;
        };
        if !tokio::fs::canonicalize(&agent.project_root)
            .await
            .is_ok_and(|current| current == *root)
        {
            return false;
        }
        let current = super::verification::workspace::capture_worktree_snapshot_including(
            root,
            &before.paths(),
            agent.workspace_capture(),
        )
        .await;
        current.is_some_and(|after| {
            before
                .changed_paths(&after)
                .iter()
                .any(|path| self.changed.contains(path))
        })
    }
}

impl CompletionGuardState {
    fn begin(
        &mut self,
        contract: TaskCompletionContract,
        verification_baseline: usize,
        review_baseline: usize,
    ) {
        *self = Self {
            contract,
            progress: RequestProgress::Open,
            verification_baseline,
            review_baseline,
            ..Self::default()
        };
    }

    fn merge_steering(
        &mut self,
        prompt: &str,
        verification_baseline: usize,
        review_baseline: usize,
    ) {
        let inferred = TaskCompletionContract::inferred(prompt);
        if supersedes_goal(prompt) {
            let superseded_goals = self.superseded_goals.saturating_add(1);
            self.begin(inferred, verification_baseline, review_baseline);
            self.superseded_goals = superseded_goals;
        } else {
            self.contract = self.contract.merge(inferred);
            self.continuation_used = false;
            self.attempts.clear();
            self.disposition = None;
        }
    }

    fn trace(&self) -> Option<CompletionGuardTrace> {
        self.disposition.map(|disposition| CompletionGuardTrace {
            contract: self.contract,
            superseded_goals: self.superseded_goals,
            attempts: self.attempts.clone(),
            disposition,
        })
    }
}

impl Agent {
    pub(super) fn task_requires_explicit_verification(&self) -> bool {
        self.completion.contract.verification_required
    }

    pub(super) fn prompt_authorizes_background_work(prompt: &str) -> bool {
        !TaskPromptKind::classify(prompt).is_continuation()
            && TaskCompletionContract::inferred(prompt).goal_kind == CompletionGoalKind::Action
    }

    pub(super) fn completion_requires_action(&self) -> bool {
        self.completion.contract.goal_kind == CompletionGoalKind::Action
    }

    pub(super) fn tool_registry_for_current_task(&self) -> Arc<ToolRegistry> {
        if !crate::tool::repair_scope::active() {
            return self.tool_registry.clone();
        }
        // A task-local boundary cannot follow delegated or detached work.
        // Keep the advertised and dispatch registries equally narrow.
        let mut tools = self.review_inspectors();
        for name in [
            "edit",
            "write",
            "apply_patch",
            "bash",
            "question",
            "todowrite",
            "set_session_title",
        ] {
            if !self.tool_registry.is_live_extension(name)
                && let Some(tool) = self.tool_registry.get(name)
            {
                tools.register(tool);
            }
        }
        Arc::new(tools)
    }

    pub(super) fn begin_inferred_completion_task(&mut self, prompt: &str) -> Option<String> {
        let prompt_kind = TaskPromptKind::classify(prompt);
        let continuation_goal = prompt_kind
            .is_continuation()
            .then(|| self.latest_explicit_human_goal())
            .flatten();
        let mut contract = if self.execution_lane.kind == ExecutionLaneKind::Parent {
            if prompt_kind.is_continuation() {
                inherited_continuation_contract(
                    self.completion.contract,
                    continuation_goal.as_deref(),
                )
            } else {
                TaskCompletionContract::inferred(prompt)
            }
        } else {
            TaskCompletionContract::informational()
        };
        if self.execution_lane.kind == ExecutionLaneKind::Parent && prompt_kind.requests_action() {
            contract = contract.merge(TaskCompletionContract::action());
        }
        if self.execution_lane.kind == ExecutionLaneKind::Parent
            && (prompt_kind == TaskPromptKind::Continuation
                || (contract.is_issue() && prompt_kind.is_continuation()))
            && self.latest_request_is_open()
        {
            // The same request goes on, so what it already did still counts.
            // After an answered request, "continue" asks for new work instead.
            self.retry_completion_task();
            self.forget_permission_denials();
            self.completion.contract = contract;
        } else {
            self.begin_completion_task(contract);
        }
        continuation_goal
    }

    /// Whether the latest request still lacks an answer the user can rely on.
    /// An answer that skipped a requested check is reported as unverified.
    fn latest_request_is_open(&self) -> bool {
        match self.completion.progress {
            RequestProgress::Unknown => false,
            RequestProgress::Open => true,
            RequestProgress::Answered => self.unconfirmed_requested_verification().is_some(),
        }
    }

    /// Record that a run ended with an accepted answer.
    pub(super) fn note_completion_answered(&mut self) {
        self.completion.progress = RequestProgress::Answered;
    }

    /// Resume the latest request after its run failed or was stopped.
    ///
    /// The guard judges the request as a whole: its contract stays in force
    /// and effects observed before the stop still count, as they do for
    /// [`Self::begin_retry_last_turn`]. The resume wording is not classified,
    /// but any instructions added to it can only make the contract stricter.
    pub(super) fn resume_completion_task(&mut self, prompt: &str) {
        if self.completion.progress != RequestProgress::Unknown {
            self.retry_completion_task();
            self.forget_permission_denials();
        } else {
            let mut contract = self.latest_explicit_human_goal().as_deref().map_or_else(
                TaskCompletionContract::action,
                TaskCompletionContract::inferred,
            );
            // The run may have made its change before the restart. Without
            // that evidence, ask for an observable action, not a second edit.
            if contract.effect != CompletionEffectRequirement::None {
                contract.effect = CompletionEffectRequirement::AnyAction;
            }
            self.begin_completion_task(contract);
        }
        if TaskPromptKind::classify(prompt) != TaskPromptKind::Continuation {
            self.completion.contract = self
                .completion
                .contract
                .merge(TaskCompletionContract::inferred(prompt));
        }
    }

    /// Let another attempt ask for a refused permission again: a denial
    /// describes the attempt it stopped. No other call of that attempt shows
    /// that the refused action was done, so only a workspace change still
    /// counts as one.
    pub(super) fn forget_permission_denials(&mut self) {
        self.completion.unavailable_approvals.clear();
        if !self.completion.permission_denials.is_empty() {
            self.completion.permission_denials.clear();
            self.completion.new_redirections.clear();
            self.completion.heard_redirections.clear();
            self.completion.action_observed = self.completion.workspace_mutated;
        }
    }

    /// Rewound files undo the effects this request was credited with.
    pub(super) fn forget_completion_effects(&mut self) {
        self.completion.action_observed = false;
        self.completion.workspace_mutated = false;
        if let Some(issue) = &mut self.completion.issue {
            issue.changed.clear();
            issue.written.clear();
            issue.inspected = false;
        }
        if let Some(pending) = &mut self.completion.pending_issue {
            *pending = PendingIssue::default();
        }
        self.completion.verification_relevant_mutation = false;
    }

    /// The latest request as the user typed it, skipping bare continuations.
    fn latest_explicit_human_goal(&self) -> Option<String> {
        self.messages.iter().rev().find_map(|message| {
            let ChatCompletionRequestMessage::User(user) = message else {
                return None;
            };
            if user.name.is_some() || goal::legacy_note(message) {
                return None;
            }
            let text = try_message_content_string(message)?;
            let text = crate::mention::typed_text(&text).trim();
            (!text.is_empty() && !TaskPromptKind::classify(text).is_continuation())
                .then(|| text.to_owned())
        })
    }

    pub(super) fn begin_workflow_task(&mut self, contract: TaskCompletionContract) {
        self.begin_completion_task(contract);
        if contract.is_issue() {
            self.completion.pending_issue = Some(PendingIssue::default());
        }
    }

    /// Only a still-open structured issue request carries over. Session
    /// links, quoted instructions and edited drafts cannot opt a turn in.
    pub(super) fn pending_issue(&self) -> Option<PendingIssue> {
        if self.completion.progress != RequestProgress::Open || !self.completion.contract.is_issue()
        {
            return None;
        }
        if let Some(pending) = &self.completion.pending_issue {
            return Some(pending.clone());
        }
        let issue = self.completion.issue.as_ref()?;
        Some(
            issue
                .before
                .as_ref()
                .map_or_else(Default::default, |(root, before)| {
                    before.pending_issue(root, &issue.written)
                }),
        )
    }

    pub(crate) fn restore_pending_issue(&mut self, pending: &PendingIssue) {
        self.begin_completion_task(TaskCompletionContract::issue_work());
        self.completion.pending_issue = Some(pending.clone());
    }

    /// Open the same observation window as a new issue task. Restoring a
    /// session, replacing the request or staying in plan mode needs no scan.
    pub(super) async fn prepare_pending_issue(&mut self) {
        if !self.completion.contract.in_mode(self.mode).is_issue() {
            return;
        }
        let Some(pending) = &self.completion.pending_issue else {
            return;
        };
        // Bind saved work to a physical project. An alias can change between
        // launches, and a different checkout may have identical dirty bytes.
        let mut before = match tokio::fs::canonicalize(&self.project_root).await {
            Ok(root) => super::verification::workspace::capture_worktree_snapshot(
                &root,
                self.workspace_capture(),
            )
            .await
            .map(|snapshot| (root, snapshot)),
            Err(_) => None,
        };
        let written = before
            .as_mut()
            .map_or_else(Default::default, |(root, snapshot)| {
                snapshot.restore_issue_edits(root, pending)
            });
        self.completion.pending_issue = None;
        self.completion.workspace_mutated = !written.is_empty();
        self.completion.action_observed = self.completion.workspace_mutated;
        self.completion.issue = Some(IssueEvidence {
            before,
            changed: written.keys().cloned().collect(),
            written,
            inspected: false,
        });
    }

    /// The successful mutation tool already recorded the exact bytes it
    /// wrote. A later read or a shell change cannot supply that provenance.
    pub(super) async fn remember_issue_writes(&mut self, paths: &[String]) {
        let Some(issue) = &mut self.completion.issue else {
            return;
        };
        let Some((root, _)) = &issue.before else {
            return;
        };
        // Look up writes under the same checkout as the original snapshot.
        let resolver = crate::tool::ProjectPathResolver::new(root);
        for path in paths {
            let Ok(resolved) = resolver.resolve_existing(path) else {
                continue;
            };
            if let Some(state) = self
                .read_tracker
                .last_read_state(resolved.canonical_path())
                .await
                && let Some(digest) = state.file_digest
            {
                issue
                    .written
                    .insert(path.clone(), format!("file:{}:{digest}", state.len));
            }
        }
    }

    pub(super) fn note_issue_paths(&mut self, paths: &[String]) {
        if let Some(issue) = &mut self.completion.issue {
            issue.changed.extend(paths.iter().cloned());
        }
    }

    pub(super) fn note_issue_inspection(&mut self) {
        if let Some(issue) = &mut self.completion.issue {
            issue.inspected = true;
        }
    }

    pub(super) fn begin_completion_task(&mut self, contract: TaskCompletionContract) {
        self.completion.begin(
            contract,
            self.verification.verification_runs.len(),
            self.self_review_runs.len(),
        );
        self.finalization.begin_task();
    }

    pub(super) fn retry_completion_task(&mut self) {
        self.completion.continuation_used = false;
        self.completion.attempts.clear();
        self.completion.disposition = None;
        if self.completion.progress == RequestProgress::Answered {
            self.completion.progress = RequestProgress::Open;
        }
        self.finalization.begin_task();
    }

    pub(super) fn merge_completion_steering(&mut self, prompt: &str) {
        if let Some(lease) = &self.goal_run_lease {
            lease.invalidate_completion_claim();
            // An explicit session objective changes only through /goal. A
            // mid-run message may add requirements without discarding the
            // original contract or its evidence baseline.
            self.completion.contract = self
                .completion
                .contract
                .merge(TaskCompletionContract::inferred(prompt));
            self.completion.continuation_used = false;
            self.completion.goal_progress_revision = 0;
            self.completion.goal_recovery_checkpoint = None;
            self.completion.goal_stagnant_reports = 0;
            self.completion.attempts.clear();
            self.completion.disposition = None;
        } else {
            self.completion.merge_steering(
                prompt,
                self.verification.verification_runs.len(),
                self.self_review_runs.len(),
            );
        }
        // Queued human steering is explicit authority for more work. It must
        // reopen finalization so a prior green gate blocks only unsolicited
        // model activity, never a newly requested review or verification.
        self.finalization.begin_task();
    }

    pub(super) fn note_completion_action(&mut self) {
        self.completion.action_observed = true;
    }

    /// The model replied, so it has read every earlier refusal. A change made
    /// in the reply that was refused cannot be the answer to the refusal.
    pub(super) fn note_completion_reply(&mut self) {
        let state = &mut self.completion;
        state.heard_redirections.append(&mut state.new_redirections);
    }

    pub(super) fn note_completion_permission_denials(
        &mut self,
        denials: Vec<String>,
        redirected: Vec<String>,
    ) {
        // Refused again without a word, it is a plain refusal again.
        let state = &mut self.completion;
        state.new_redirections.retain(|it| !denials.contains(it));
        state.heard_redirections.retain(|it| !denials.contains(it));
        state.new_redirections.extend(redirected);
        for denial in denials {
            if !self.completion.permission_denials.contains(&denial) {
                self.completion.permission_denials.push(denial);
            }
        }
    }

    pub(super) fn completion_has_permission_denial(&self) -> bool {
        !self.completion.permission_denials.is_empty()
    }

    pub(super) fn note_goal_progress(&mut self) {
        self.completion.goal_progress_revision =
            self.completion.goal_progress_revision.saturating_add(1);
    }

    /// Record that this turn mutated an input verification can observe.
    pub(super) fn note_completion_verification_relevant_mutation(&mut self) {
        self.completion.verification_relevant_mutation = true;
    }

    pub(super) fn note_completion_workspace_mutation(&mut self) {
        if let Some(lease) = &self.goal_run_lease {
            lease.invalidate_completion_claim();
        }
        self.completion.action_observed = true;
        self.completion.workspace_mutated = true;
        // The user said what to do instead of these, and a change followed.
        let answered = std::mem::take(&mut self.completion.heard_redirections);
        self.completion
            .permission_denials
            .retain(|subject| !answered.contains(subject));
        self.finalization.note_workspace_change();
    }

    /// The requested change is made, but not in this workspace: there is
    /// nothing here to check or review.
    pub(super) fn note_completion_changes_await_merge(&mut self) {
        self.completion.action_observed = true;
        self.completion.changes_await_merge = true;
    }

    pub(super) fn note_completion_pending_work_started(&mut self) {
        self.completion.action_observed = true;
        self.completion.pending_work_started = true;
    }

    pub(crate) fn completion_guard_trace(&self) -> Option<CompletionGuardTrace> {
        self.completion.trace()
    }

    pub(super) async fn completion_guard_verdict(
        &mut self,
        response: &str,
    ) -> CompletionGuardVerdict {
        self.revalidate_verification_for_delivery(self.completion.verification_baseline)
            .await;
        let delivered_gate_became_stale = self
            .verification
            .verification_runs
            .get(self.completion.verification_baseline..)
            .and_then(|runs| runs.last())
            .is_some_and(|run| run.status == crate::verification::VerificationRunStatus::Stale);
        if delivered_gate_became_stale {
            // Keep the finalization phase aligned with the typed delivery
            // binding. This also covers headless runs and repository-state
            // changes that do not surface through the interactive volatile
            // context refresh.
            self.note_external_finalization_workspace_change();
        }
        // This candidate answer is the parent's response to any outstanding
        // reviewer critique, so its disposition is decided here. Recording it
        // only at the finalization ladder's repair step is not enough: queued
        // steering restarts the ladder at the review step, so that step is
        // skipped and the succeeded review row keeps no disposition — which the
        // review check reads as permanently missing from then on.
        self.finalize_pending_self_review(response);
        let signals = response_signals(response);
        let mut evidence = self.completion_decision_evidence(signals).await;
        // Ordinary prompts can use checks outside our evidence system (#265).
        // An issue workflow requires verification, a goal also requires review.
        let mut gaps = completion_gaps(&evidence, self.goal_run_lease.is_some());
        if matches!(
            evidence.contract.intent,
            TaskIntent::Review | TaskIntent::Diagnosis
        ) && evidence.contract.effect == CompletionEffectRequirement::None
            && (signals.promises_future_action || self.goal_run_lease.is_some())
            && !evidence.action_observed
        {
            // Inspection may already be available through snippets, mentions
            // or prior turns. Require progress for an explicit goal or when
            // the response itself says the inspection is still ahead of it.
            gaps.push(CompletionGap::RequestedActionMissing);
        }
        if let Some(lease) = self.goal_run_lease.as_ref()
            && self.execution_lane.kind == ExecutionLaneKind::Parent
            && !self.goal.completion_claimed(lease).await
        {
            gaps.push(CompletionGap::GoalCompletionUnconfirmed);
        }
        if let Some(lease) = &self.goal_run_lease
            && let Some(goal) = self.goal.snapshot_for_run(lease).await
            && reports_unfinished_goal_work(response, &goal.objective)
        {
            gaps.push(CompletionGap::GoalWorkRemaining);
        }
        // An assertion in the answer is a delivery check, never authority to
        // run tools or start a goal retry. Preserve any stronger existing gap.
        if signals.claimed_test_pass {
            let tests = self.test_pass_evidence();
            if tests != CompletionCheckEvidence::Satisfied {
                if gaps.is_empty() {
                    gaps.push(CompletionGap::TestPassUnconfirmed);
                }
                evidence.verification = tests;
            } else if matches!(
                evidence.verification,
                CompletionCheckEvidence::NotRequired | CompletionCheckEvidence::Skipped(_)
            ) {
                evidence.verification = tests;
            }
        }
        // An unavailable prompt can leave a required action or check missing,
        // but does not discredit success through another permitted approach.
        if !self.completion.unavailable_approvals.is_empty()
            && !signals.explicit_cancellation
            && (signals.explicit_blocker
                || gaps.iter().any(|gap| {
                    matches!(
                        gap,
                        CompletionGap::RequestedActionMissing
                            | CompletionGap::WorkspaceMutationMissing
                            | CompletionGap::PlanMutationMissing
                            | CompletionGap::VerificationMissing
                            | CompletionGap::TestPassUnconfirmed
                    )
                }))
        {
            gaps.insert(0, CompletionGap::ApprovalUnavailable);
        }
        self.record_completion_attempt(evidence, signals, &gaps);
        self.decide_completion(signals, gaps)
    }

    /// A response containing only known, unapprovable retries cannot add evidence.
    pub(super) async fn repeated_unavailable_approval(&mut self) -> CompletionGuardFailure {
        let signals = CompletionResponseSignals::default();
        let evidence = self.completion_decision_evidence(signals).await;
        let mut gaps = completion_gaps(&evidence, self.goal_run_lease.is_some());
        gaps.insert(0, CompletionGap::ApprovalUnavailable);
        self.record_completion_attempt(evidence, signals, &gaps);
        self.record_failure(CompletionGuardFailure::from_gaps(gaps))
    }

    /// The provider made a claim but never delivered an answer. Keep any
    /// blockers without treating an empty string as a reply to a reviewer.
    pub(super) async fn missing_goal_answer(&mut self) -> CompletionGuardFailure {
        self.revalidate_verification_for_delivery(self.completion.verification_baseline)
            .await;
        let signals = CompletionResponseSignals::default();
        let evidence = self.completion_decision_evidence(signals).await;
        let mut gaps = completion_gaps(&evidence, true);
        gaps.push(CompletionGap::GoalAnswerMissing);
        self.record_completion_attempt(evidence, signals, &gaps);
        self.record_failure(CompletionGuardFailure::from_gaps(gaps))
    }

    fn record_completion_attempt(
        &mut self,
        evidence: CompletionDecisionEvidence,
        response_signals: CompletionResponseSignals,
        gaps: &[CompletionGap],
    ) {
        let ordinal = self.completion.attempts.len().saturating_add(1);
        self.completion.attempts.push(CompletionGuardAttempt {
            ordinal,
            evidence,
            response_signals,
            gaps: gaps.to_vec(),
        });
    }

    fn decide_completion(
        &mut self,
        signals: CompletionResponseSignals,
        gaps: Vec<CompletionGap>,
    ) -> CompletionGuardVerdict {
        if self.completion_has_permission_denial()
            || gaps.contains(&CompletionGap::ApprovalUnavailable)
        {
            let failure = CompletionGuardFailure::from_gaps(gaps);
            return self.reject_reported_completion(failure.outcome, failure.gaps, &failure.detail);
        }
        if signals.explicit_cancellation {
            return self.reject_reported_completion(
                CompletionFailureOutcome::Cancelled,
                gaps,
                "Completion cancelled: the assistant explicitly reported cancellation.",
            );
        }
        if signals.explicit_blocker {
            return self.reject_reported_completion(
                CompletionFailureOutcome::Blocked,
                gaps,
                "Completion blocked: the assistant explicitly reported an unresolved blocker.",
            );
        }
        let unfinished_goal = gaps.iter().any(|gap| {
            matches!(
                gap,
                CompletionGap::GoalWorkRemaining | CompletionGap::GoalCompletionUnconfirmed
            )
        });
        let goal_needs_verification = self.goal_run_lease.is_some()
            && !gaps.is_empty()
            && gaps.iter().all(|gap| {
                matches!(
                    gap,
                    CompletionGap::VerificationMissing | CompletionGap::VerificationStale
                )
            });
        if (unfinished_goal || goal_needs_verification)
            && !gaps.iter().any(CompletionGap::is_external_blocker)
        {
            let revision = self.completion.goal_progress_revision;
            let progressed = self
                .completion
                .goal_recovery_checkpoint
                .is_some_and(|checkpoint| checkpoint != revision)
                || (self.completion.goal_recovery_checkpoint.is_none() && revision > 0);
            self.completion.goal_recovery_checkpoint = Some(revision);
            self.completion.goal_stagnant_reports = if progressed {
                0
            } else {
                self.completion.goal_stagnant_reports.saturating_add(1)
            };
            if self.completion.goal_stagnant_reports < 3 {
                let detail = gaps
                    .iter()
                    .map(CompletionGap::label)
                    .collect::<Vec<_>>()
                    .join("; ");
                self.completion.disposition = Some(CompletionGuardDisposition::Continued);
                return CompletionGuardVerdict::Continue {
                    note: format!(
                        "The active goal is not complete ({detail}). Continue the original objective using current evidence. Do not repeat a status report without making progress; preserve the user's scope, requested checks, and permissions. Run requested checks directly so their failures are visible. Call goal_complete alone only after the full objective is satisfied and verified."
                    ),
                };
            }
            let failure = CompletionGuardFailure::from_gaps(gaps);
            return self.reject_reported_completion(failure.outcome, failure.gaps, &failure.detail);
        }
        if gaps.is_empty() {
            self.completion.disposition = Some(CompletionGuardDisposition::Accepted);
            return CompletionGuardVerdict::Accept;
        }
        // One correction for implementation and one for the final checks.
        // Never reinterpret ordinary chat, retry a denial, or relax a gate.
        if self.completion.contract.in_mode(self.mode).is_issue()
            && self.completion.attempts.len() <= 2
            && gaps.iter().all(|gap| {
                matches!(
                    gap,
                    CompletionGap::WorkspaceMutationMissing
                        | CompletionGap::VerificationMissing
                        | CompletionGap::VerificationStale
                ) || matches!(gap, CompletionGap::VerificationBlocked(reason) if reason == "failed")
            })
        {
            let missing = gaps
                .iter()
                .map(CompletionGap::label)
                .collect::<Vec<_>>()
                .join(", ");
            self.completion.disposition = Some(CompletionGuardDisposition::Continued);
            return CompletionGuardVerdict::Continue {
                note: format!(
                    "The issue is still open locally ({missing}). Check the acceptance criteria against the files. Fix what is missing or show why the existing implementation already satisfies them. Run the project tests on the final files, or the build if there are no tests. Run each configured check exactly as written in its own Bash call from the project root. Do not append review commands or filters. Address failures within scope. If blocked, explain the precise blocker. Keep permissions unchanged and do not publish."
                ),
            };
        }
        // Ordinary task gaps are reported without another model turn (#265).
        let failure = CompletionGuardFailure::from_gaps(gaps);
        self.reject_reported_completion(failure.outcome, failure.gaps, &failure.detail)
    }

    fn reject_reported_completion(
        &mut self,
        outcome: CompletionFailureOutcome,
        gaps: Vec<CompletionGap>,
        detail: &str,
    ) -> CompletionGuardVerdict {
        CompletionGuardVerdict::Reject(self.record_failure(CompletionGuardFailure {
            outcome,
            gaps,
            detail: detail.to_string(),
        }))
    }

    fn record_failure(&mut self, failure: CompletionGuardFailure) -> CompletionGuardFailure {
        self.completion.disposition = Some(match failure.outcome {
            CompletionFailureOutcome::Unverified => CompletionGuardDisposition::Unverified,
            CompletionFailureOutcome::Blocked => CompletionGuardDisposition::Blocked,
            CompletionFailureOutcome::Failed => CompletionGuardDisposition::Failed,
            CompletionFailureOutcome::Cancelled => CompletionGuardDisposition::Cancelled,
        });
        failure
    }

    async fn completion_decision_evidence(
        &self,
        signals: CompletionResponseSignals,
    ) -> CompletionDecisionEvidence {
        let todos = if let Some(store) = &self.todo_store {
            let store = store.lock().await;
            store
                .todos()
                .iter()
                .fold(CompletionTodoEvidence::default(), |mut evidence, todo| {
                    match todo.status {
                        crate::todo::TodoStatus::Pending => evidence.pending += 1,
                        crate::todo::TodoStatus::InProgress => evidence.in_progress += 1,
                        crate::todo::TodoStatus::Completed => evidence.completed += 1,
                        crate::todo::TodoStatus::Cancelled => evidence.cancelled += 1,
                    }
                    evidence
                })
        } else {
            CompletionTodoEvidence::default()
        };
        let interactions = match &self.interaction {
            Some(interaction) => interaction.pending_count().await,
            None => 0,
        };
        let (background_running, terminal_running) = tokio::join!(
            self.background_tasks.has_running(),
            self.terminals.has_running()
        );
        let subagents = usize::from(
            self.subagent_runner
                .as_ref()
                .is_some_and(|runner| runner.subagents().has_running()),
        );
        // A goal can request an edit through a writer. Check its delivery
        // here, independently of how the model tried to do it. This must not
        // grant background work or turn the model's own tool calls into intent.
        let mut contract = self.completion.contract.in_mode(self.mode);
        if self.active_persona.builtin() == Some(AgentMode::Coding)
            && !contract.bounded_read_only
            && matches!(
                contract.effect,
                CompletionEffectRequirement::None | CompletionEffectRequirement::AnyAction
            )
            && let Some(lease) = &self.goal_run_lease
            && requests_delegated_change(&lease.record.objective)
        {
            contract = contract.merge(TaskCompletionContract::workspace_action());
        }
        let (workspace_mutated, mutation_declared_unnecessary) = if contract.is_issue() {
            match &self.completion.issue {
                Some(issue) => (
                    self.completion.workspace_mutated && issue.has_change(self).await,
                    issue.inspected
                        && signals.mutation_unnecessary
                        && !self.completion.changes_await_merge,
                ),
                None => (false, false),
            }
        } else {
            (
                self.completion.workspace_mutated,
                signals.mutation_unnecessary || self.completion.changes_await_merge,
            )
        };
        CompletionDecisionEvidence {
            contract,
            todos,
            action_observed: self.completion.action_observed,
            workspace_mutated,
            plan_mutated: self.completion.plan_mutated,
            mutation_declared_unnecessary,
            permission_denials: self.completion.permission_denials.clone(),
            pending_work_started: self.completion.pending_work_started,
            verification: self.completion_verification_evidence(),
            review: match self.goal_checkout_review().await {
                Some(evidence) => evidence,
                None => self.completion_review_evidence(),
            },
            pending: CompletionPendingEvidence {
                interactions,
                subagents,
                background_tasks: usize::from(background_running),
                terminals: usize::from(terminal_running),
                // Peer/background waits return `AgentRunResult::Waiting` before
                // this gate. Keep an explicit typed slot so future wait kinds
                // cannot be accidentally omitted from the decision contract.
                external_waits: 0,
            },
        }
    }

    /// A check waking the terminal continues the same task. The result can
    /// update a check opened before the wait, so a new length snapshot would
    /// omit it. Other wakes must not bring earlier checks into a new report.
    pub(crate) fn verification_report_baseline(&self) -> usize {
        if let Some((wait, _)) = &self.delivered_background_wake
            && self
                .verification
                .background_verification_bindings
                .contains_key(&wait.target_incarnation)
        {
            return self.completion.verification_baseline;
        }
        self.verification_runs().len()
    }

    /// A check added since admission must survive even if steering replaced
    /// the task. Continuations can also retry an existing check in place,
    /// and edits can invalidate passes that predate this task.
    pub(crate) fn verification_checkpoint_needed(&self, at_admission: usize) -> bool {
        let runs = self.verification_runs();
        !runs.is_empty()
            && (runs.len() != at_admission
                || !self.current_completion_verification_runs().is_empty()
                || self.completion.verification_relevant_mutation)
    }

    pub(super) fn current_completion_verification_runs(
        &self,
    ) -> &[crate::verification::VerificationRunRecord] {
        self.verification
            .verification_runs
            .get(self.completion.verification_baseline..)
            .unwrap_or_default()
    }

    /// Only a test run from this task can substantiate a pass. A build,
    /// explicit skip or an earlier task's successful run cannot.
    fn test_pass_evidence(&self) -> CompletionCheckEvidence {
        let runs = self.current_completion_verification_runs();
        let run = runs
            .iter()
            .rev()
            .find(|run| run.kind == crate::verification::VerificationKind::Test)
            .map(|latest| self.delivery_check(runs, latest));
        match run.map(Self::verification_run_evidence) {
            None | Some(CompletionCheckEvidence::Skipped(_)) => CompletionCheckEvidence::Missing,
            Some(evidence) => evidence,
        }
    }

    /// Report a missing requested check at delivery without forcing another model turn.
    /// Implicit post-edit checks remain advisory for ordinary tasks.
    pub(crate) fn unconfirmed_requested_verification(&self) -> Option<CompletionGuardFailure> {
        // The workspace can still change between the agent verdict and delivery.
        if self
            .completion
            .attempts
            .last()
            .is_some_and(|attempt| attempt.response_signals.claimed_test_pass)
            && self.test_pass_evidence() != CompletionCheckEvidence::Satisfied
        {
            return Some(CompletionGuardFailure::from_gaps(vec![
                CompletionGap::TestPassUnconfirmed,
            ]));
        }
        if self.mode == AgentMode::Planning {
            return None;
        }
        if !self.task_requires_explicit_verification()
            && self.verification.requested_shell_checks.is_empty()
            && self.verification.requested_cargo_checks.is_empty()
        {
            return None;
        }
        let gap = match self.completion_verification_evidence() {
            CompletionCheckEvidence::Missing => CompletionGap::VerificationMissing,
            CompletionCheckEvidence::Stale => CompletionGap::VerificationStale,
            CompletionCheckEvidence::Blocked(reason)
                if self.completion.contract.is_issue()
                    || self
                        .current_completion_verification_runs()
                        .last()
                        .is_some_and(|run| {
                            run.status == crate::verification::VerificationRunStatus::Blocked
                        }) =>
            {
                CompletionGap::VerificationBlocked(reason)
            }
            _ => return None,
        };
        Some(CompletionGuardFailure::from_gaps(vec![gap]))
    }

    pub(super) fn completion_verification_evidence(&self) -> CompletionCheckEvidence {
        let requested = &self.verification.requested_shell_checks;
        let requested_cargo = &self.verification.requested_cargo_checks;
        let required = self.completion.contract.verification_required
            || self.completion.verification_relevant_mutation
            || !requested.is_empty()
            || !requested_cargo.is_empty();
        if !required {
            return CompletionCheckEvidence::NotRequired;
        }
        let runs = self.current_completion_verification_runs();
        let root = self.project_root.canonicalize().ok();
        for requested_check in requested {
            if !root.as_ref().is_some_and(|root| {
                root.join(&requested_check.1)
                    .canonicalize()
                    .is_ok_and(|script| script.starts_with(root) && script.is_file())
            }) {
                return CompletionCheckEvidence::Missing;
            }
            if let Err(missing) = Self::require_check(runs, root.as_deref(), |command| {
                super::verification::command_has_shell_check(command, requested_check)
            }) {
                return missing;
            }
        }
        for requested_check in requested_cargo {
            if let Err(missing) = Self::require_check(runs, root.as_deref(), |command| {
                self.command_matches_requested_cargo(command, requested_check)
            }) {
                return missing;
            }
        }
        if self.completion.contract.in_mode(self.mode).is_issue() {
            return self.issue_verification_evidence();
        }
        let run = if self.completion.contract.verification_required && !requested.is_empty() {
            runs.iter().rev().find(|run| {
                run.checks.iter().any(|check| {
                    !requested.iter().any(|script| {
                        super::verification::command_has_shell_check(&check.command, script)
                    }) || requested_cargo
                        .iter()
                        .any(|cargo| self.command_matches_requested_cargo(&check.command, cargo))
                })
            })
        } else {
            runs.last()
        };
        let evidence = run.map_or(CompletionCheckEvidence::Missing, |latest| {
            Self::verification_run_evidence(self.delivery_check(runs, latest))
        });
        if self.completion.contract.verification_required
            && !requested.is_empty()
            && matches!(evidence, CompletionCheckEvidence::Skipped(_))
        {
            CompletionCheckEvidence::Missing
        } else {
            evidence
        }
    }

    fn require_check(
        runs: &[crate::verification::VerificationRunRecord],
        root: Option<&std::path::Path>,
        matches: impl Fn(&str) -> bool,
    ) -> std::result::Result<(), CompletionCheckEvidence> {
        let run = runs.iter().rev().find(|run| {
            run.checks.iter().any(|check| {
                matches(&check.command)
                    && match check.binding.as_ref() {
                        Some(crate::verification::VerificationBinding::Bound {
                            identity, ..
                        }) => root == Some(std::path::Path::new(&identity.command_cwd)),
                        _ => true,
                    }
            })
        });
        match run.map(Self::verification_run_evidence) {
            Some(CompletionCheckEvidence::Satisfied) => Ok(()),
            Some(CompletionCheckEvidence::Stale) => Err(CompletionCheckEvidence::Stale),
            Some(CompletionCheckEvidence::Blocked(reason)) => {
                Err(CompletionCheckEvidence::Blocked(reason))
            }
            _ => Err(CompletionCheckEvidence::Missing),
        }
    }

    fn command_matches_requested_cargo(&self, command: &str, requested: &str) -> bool {
        super::verification::command_has_cargo_check(command, requested)
            || self
                .tool_registry
                .get("bash")
                .and_then(|tool| tool.verification_command_rewrite(command))
                .is_some_and(|rewritten| {
                    super::verification::command_has_cargo_check(&rewritten, requested)
                })
    }

    pub(super) fn verification_run_evidence(
        run: &crate::verification::VerificationRunRecord,
    ) -> CompletionCheckEvidence {
        use crate::verification::{VerificationBinding, VerificationRunStatus};
        let bindings_fresh = !run.checks.is_empty()
            && run.checks.iter().all(|check| {
                matches!(
                    (check.binding.as_ref(), check.delivered_binding.as_ref()),
                    (
                        Some(VerificationBinding::Bound { digest: before, .. }),
                        Some(VerificationBinding::Bound { digest: delivered, .. })
                    ) if before == delivered
                )
            });
        match run.status {
            VerificationRunStatus::Passed | VerificationRunStatus::Unstable
                if run.observed_final_workspace == Some(true) && bindings_fresh =>
            {
                CompletionCheckEvidence::Satisfied
            }
            VerificationRunStatus::Passed
            | VerificationRunStatus::Unstable
            | VerificationRunStatus::Stale => CompletionCheckEvidence::Stale,
            VerificationRunStatus::Incomplete | VerificationRunStatus::Interrupted
                if run.terminal_reason_kind.is_some_and(|reason| {
                    matches!(
                        reason,
                        crate::verification::VerificationTerminalReason::Irrelevant
                            | crate::verification::VerificationTerminalReason::PolicyDisabled
                            | crate::verification::VerificationTerminalReason::UserSkipped
                            | crate::verification::VerificationTerminalReason::Delegated
                            | crate::verification::VerificationTerminalReason::TimeLimit
                            | crate::verification::VerificationTerminalReason::ApprovalNeeded
                    )
                }) =>
            {
                CompletionCheckEvidence::Skipped(run.terminal_reason_kind.map_or_else(
                    || "typed_skip".to_string(),
                    |reason| reason.label().to_string(),
                ))
            }
            VerificationRunStatus::Blocked if run.final_files_unconfirmed() => {
                CompletionCheckEvidence::Blocked("final_files_unconfirmed".to_string())
            }
            VerificationRunStatus::Failed | VerificationRunStatus::Blocked => {
                CompletionCheckEvidence::Blocked(run.terminal_reason_kind.map_or_else(
                    || run.status.label().to_string(),
                    |reason| reason.label().to_string(),
                ))
            }
            VerificationRunStatus::Running
            | VerificationRunStatus::Incomplete
            | VerificationRunStatus::Interrupted => CompletionCheckEvidence::Missing,
        }
    }

    /// Unapplied delegated work cannot satisfy a retained goal. The recovery
    /// record survives a resume and reflects an explicit user decision.
    async fn goal_checkout_review(&self) -> Option<CompletionCheckEvidence> {
        let lease = self
            .goal_run_lease
            .as_ref()
            .filter(|lease| !lease.is_invalidated())?;
        if self.execution_lane.kind != ExecutionLaneKind::Parent {
            return None;
        }
        let pending = match (&self.session_storage, self.parent_session_id()) {
            (Some(storage), Some(session)) => {
                match storage
                    .has_pending_goal_checkout(session, lease.record.created_at_ms)
                    .await
                {
                    Ok(pending) => pending,
                    Err(_) => {
                        return Some(CompletionCheckEvidence::Blocked(
                            "merge_status_unavailable".into(),
                        ));
                    }
                }
            }
            _ => self.completion.changes_await_merge,
        };
        pending.then(|| CompletionCheckEvidence::Blocked("merge_pending".into()))
    }

    fn completion_review_evidence(&self) -> CompletionCheckEvidence {
        if !self.completion.workspace_mutated {
            return CompletionCheckEvidence::NotRequired;
        }
        let Some(review) = self
            .self_review_runs
            .get(self.completion.review_baseline..)
            .and_then(|runs| runs.last())
        else {
            return CompletionCheckEvidence::Skipped(format!(
                "policy_or_eligibility:{}",
                self.self_review.mode().describe(self.approval_level())
            ));
        };
        match (review.status, review.disposition) {
            (_, Some(_)) => CompletionCheckEvidence::Satisfied,
            (SelfReviewRunStatus::Running | SelfReviewRunStatus::Succeeded, None) => {
                CompletionCheckEvidence::Missing
            }
            (status, None) => CompletionCheckEvidence::Blocked(status.label().to_string()),
        }
    }
}

fn completion_gaps(
    evidence: &CompletionDecisionEvidence,
    include_checks: bool,
) -> Vec<CompletionGap> {
    let mut gaps: Vec<_> = evidence
        .permission_denials
        .iter()
        .cloned()
        .map(CompletionGap::PermissionDenied)
        .collect();
    if evidence.todos.pending > 0 {
        gaps.push(CompletionGap::PendingTodos(evidence.todos.pending));
    }
    if evidence.todos.in_progress > 0 {
        gaps.push(CompletionGap::InProgressTodos(evidence.todos.in_progress));
    }
    match evidence.contract.effect {
        CompletionEffectRequirement::None => {}
        CompletionEffectRequirement::AnyAction if !evidence.action_observed => {
            gaps.push(CompletionGap::RequestedActionMissing);
        }
        CompletionEffectRequirement::WorkspaceMutation
        | CompletionEffectRequirement::IssueResolution
            if !evidence.workspace_mutated && !evidence.mutation_declared_unnecessary =>
        {
            gaps.push(CompletionGap::WorkspaceMutationMissing);
        }
        CompletionEffectRequirement::PlanMutation if !evidence.plan_mutated => {
            gaps.push(CompletionGap::PlanMutationMissing);
        }
        CompletionEffectRequirement::AnyAction
        | CompletionEffectRequirement::WorkspaceMutation
        | CompletionEffectRequirement::IssueResolution
        | CompletionEffectRequirement::PlanMutation => {}
    }
    if include_checks || evidence.contract.is_issue() {
        push_check_gap(&mut gaps, &evidence.verification, true);
    }
    if include_checks {
        push_check_gap(&mut gaps, &evidence.review, false);
    }
    let structured_work = evidence.contract.goal_kind == CompletionGoalKind::Action
        || evidence.pending_work_started
        || evidence.todos.pending > 0
        || evidence.todos.in_progress > 0;
    if structured_work {
        if evidence.pending.interactions > 0 {
            gaps.push(CompletionGap::InteractionPending(
                evidence.pending.interactions,
            ));
        }
        if evidence.pending.subagents > 0 {
            gaps.push(CompletionGap::SubagentPending(evidence.pending.subagents));
        }
        if evidence.pending.background_tasks > 0 {
            gaps.push(CompletionGap::BackgroundTaskPending(
                evidence.pending.background_tasks,
            ));
        }
        if evidence.pending.terminals > 0 {
            gaps.push(CompletionGap::TerminalPending(evidence.pending.terminals));
        }
        if evidence.pending.external_waits > 0 {
            gaps.push(CompletionGap::ExternalWaitPending(
                evidence.pending.external_waits,
            ));
        }
    }
    gaps
}

fn push_check_gap(
    gaps: &mut Vec<CompletionGap>,
    evidence: &CompletionCheckEvidence,
    verification: bool,
) {
    match evidence {
        CompletionCheckEvidence::NotRequired
        | CompletionCheckEvidence::Satisfied
        | CompletionCheckEvidence::Skipped(_) => {}
        CompletionCheckEvidence::Missing if verification => {
            gaps.push(CompletionGap::VerificationMissing)
        }
        CompletionCheckEvidence::Missing => gaps.push(CompletionGap::ReviewMissing),
        CompletionCheckEvidence::Stale if verification => {
            gaps.push(CompletionGap::VerificationStale)
        }
        CompletionCheckEvidence::Stale => gaps.push(CompletionGap::ReviewStale),
        CompletionCheckEvidence::Blocked(reason) if verification => {
            gaps.push(CompletionGap::VerificationBlocked(reason.clone()))
        }
        CompletionCheckEvidence::Blocked(reason) => {
            gaps.push(CompletionGap::ReviewBlocked(reason.clone()))
        }
    }
}

/// The response without its code blocks and quoted lines, which show text
/// instead of saying it. A Markdown parser finds them, because an example can
/// hold fences of its own and can stand in a list.
fn without_examples(response: &str) -> String {
    use pulldown_cmark::{Event, Parser, Tag};

    let mut kept = String::with_capacity(response.len());
    let mut position = 0;
    for (event, range) in Parser::new(response).into_offset_iter() {
        let quote = match event {
            Event::Start(Tag::CodeBlock(_)) => false,
            Event::Start(Tag::BlockQuote(_)) => true,
            _ => continue,
        };
        if range.start < position {
            continue;
        }
        kept.push_str(&response[position..range.start]);
        kept.push('\n');
        if quote {
            // Markdown lets a quote run on into the next line. The writer
            // rarely means that, so a line without the mark still counts.
            let own = |line: &&str| !line.trim_start().starts_with('>');
            for line in response[range.clone()].lines().filter(own) {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        position = range.end;
    }
    kept.push_str(&response[position..]);
    kept
}

// A positive admission of unfinished work is enough to keep a goal from
// completing. Absence of this signal is not proof that the goal is complete.
fn reports_unfinished_goal_work(response: &str, objective: &str) -> bool {
    let objective_words = normalized_words(objective);
    let directive = action_directive(&objective_words);
    let reporting = [
        "list ",
        "identify ",
        "find ",
        "show ",
        "report ",
        "summarize ",
    ]
    .iter()
    .any(|prefix| directive.starts_with(prefix));
    without_examples(response).lines().any(|line| {
        if line.contains("\\\"") {
            return false;
        }
        let mut plain = String::with_capacity(line.len());
        for (index, part) in line.split('`').enumerate() {
            if index % 2 == 0 {
                plain.push_str(part);
            }
            plain.push(' ');
        }
        let mut unquoted = String::with_capacity(plain.len());
        for (index, part) in plain.split('"').enumerate() {
            if index % 2 == 0 {
                unquoted.push_str(part);
            }
            unquoted.push(' ');
        }
        unquoted
            .split(['.', '!', '?', ';'])
            .any(|clause| unfinished_clause(clause, &objective_words, reporting))
    })
}

fn unfinished_clause(clause: &str, objective_words: &str, reporting: bool) -> bool {
    let normalized = normalized_words(clause);
    let words = normalized.split_whitespace().collect::<Vec<_>>();
    words.iter().enumerate().any(|(index, word)| {
        if !matches!(*word, "remain" | "remains" | "remaining" | "still") {
            return false;
        }
        let context = &words[index.saturating_sub(6)..(index + 6).min(words.len())];
        if context.iter().any(|word| {
            matches!(
                *word,
                "no" | "none" | "nothing" | "zero" | "0" | "not" | "never"
            )
        }) {
            return false;
        }
        let requested_work = context.iter().any(|word| {
            matches!(
                *word,
                "file"
                    | "files"
                    | "test"
                    | "tests"
                    | "check"
                    | "checks"
                    | "task"
                    | "tasks"
                    | "item"
                    | "items"
                    | "step"
                    | "steps"
                    | "requirement"
                    | "requirements"
                    | "work"
                    | "implementation"
            )
        });
        requested_work
            && context.iter().any(|word| {
                matches!(
                    *word,
                    "unreviewed" | "untested" | "unverified" | "unimplemented" | "unfinished"
                ) && !(reporting && objective_words.split_whitespace().any(|part| part == *word))
            })
    })
}

fn response_signals(response: &str) -> CompletionResponseSignals {
    let normalized = normalized_words(response);
    CompletionResponseSignals {
        claimed_test_pass: claims_passing_tests(response),
        promises_future_action: contains_any_phrase(
            &normalized,
            &[
                "i will",
                "i ll",
                "next i",
                "i need to",
                "i can now",
                "then i",
                "zaraz zrobie",
                "nastepnie",
                "musze jeszcze",
            ],
        ),
        explicit_blocker: normalized == "blocked"
            || normalized.starts_with("blocked ")
            || contains_any_phrase(
                &normalized,
                &[
                    "i am blocked",
                    "i m blocked",
                    "cannot proceed",
                    "can t proceed",
                    "unable to proceed",
                    "need your input",
                    "requires user input",
                    "permission denied",
                    "jestem zablokowany",
                    "nie moge kontynuowac",
                    "nie mogę kontynuować",
                    "potrzebuje decyzji",
                    "potrzebuję decyzji",
                ],
            ),
        explicit_cancellation: contains_any_phrase(
            &normalized,
            &[
                "task canceled",
                "task cancelled",
                "request canceled",
                "request cancelled",
                "zadanie anulowane",
            ],
        ),
        mutation_unnecessary: contains_any_phrase(
            &normalized,
            &[
                "no change was needed",
                "no changes were needed",
                "no code change is needed",
                "nothing to change",
                "already implemented",
                "already correct",
                "zmiany nie sa potrzebne",
                "zmiany nie są potrzebne",
                "nie trzeba nic zmieniac",
                "nie trzeba nic zmieniać",
                "juz zaimplementowane",
                "już zaimplementowane",
            ],
        ),
    }
}

fn inherited_continuation_contract(
    current: TaskCompletionContract,
    previous_goal: Option<&str>,
) -> TaskCompletionContract {
    if current != TaskCompletionContract::informational() {
        return current;
    }
    previous_goal
        .map(TaskCompletionContract::inferred)
        .unwrap_or_else(TaskCompletionContract::action)
}

// The web review composer sends numbered Ask/Fix entries. The explanatory
// bullet for Fix is present even when the user sent only questions.
fn review_comment_contract(prompt: &str) -> Option<TaskCompletionContract> {
    let mut lines = prompt.trim_start().lines();
    let heading = lines.next()?;
    if !heading.starts_with("Review comments on ")
        || !heading.ends_with("Handle each one:")
        || lines.next()? != "- Ask: answer the question; do not edit files for it."
        || lines.next()? != "- Fix: make the change, editing only the file named."
    {
        return None;
    }

    let mut entries = lines.filter_map(|line| {
        let (index, entry) = line.split_once(". ")?;
        if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let (kind, path) = entry.split_once(" — ")?;
        (!path.is_empty() && matches!(kind, "Ask" | "Fix" | "Note")).then_some(kind)
    });
    let has_fix = entries.next()? == "Fix" || entries.any(|entry| entry == "Fix");
    Some(TaskCompletionContract {
        intent: TaskIntent::Review,
        ..if has_fix {
            TaskCompletionContract::workspace_action()
        } else {
            TaskCompletionContract {
                bounded_read_only: true,
                ..TaskCompletionContract::informational()
            }
        }
    })
}

// Keep quoted examples and command arguments opaque to the directive scan.
// Punctuation inside paths such as calc.py does not end a clause.
fn unquoted_prose(prompt: &str) -> String {
    let mut prose = String::with_capacity(prompt.len());
    let mut quoted_until = None;
    let mut previous_is_word = false;
    let mut characters = prompt.chars().peekable();
    while let Some(character) = characters.next() {
        if let Some(delimiter) = quoted_until {
            if character == delimiter {
                quoted_until = None;
            } else if character == '\\' {
                characters.next();
            }
            continue;
        }

        quoted_until = match character {
            '"' | '\x60' => Some(character),
            '\'' if !previous_is_word => Some(character),
            '“' => Some('”'),
            '‘' => Some('’'),
            _ => None,
        };
        if quoted_until.is_some() {
            prose.push_str(" quoted ");
        } else if matches!(character, ';' | '\n')
            || matches!(character, '.' | '?' | '!')
                && characters.peek().is_none_or(|next| next.is_whitespace())
        {
            // A question can request work, but cannot attest to its success.
            if character == '?' {
                prose.push('?');
            }
            prose.push('\n');
        } else {
            prose.push(character);
        }
        previous_is_word = character.is_alphanumeric();
    }
    prose
}

/// Clauses that ask for an answer without any tool use.
const NO_TOOLS_DIRECTIVES: &[&str] = &[
    "without using any tools",
    "without using tools",
    "do not use tools",
    "do not use any tools",
    "don t use tools",
    "don t use any tools",
    "no tools",
    "without any tools",
    "without tools",
    "without tool calls",
    "nie używaj narzędzi",
    "bez uzywania narzedzi",
    "bez używania narzędzi",
    "bez narzedzi",
    "bez narzędzi",
];

/// Clauses that forbid changing the workspace or running commands.
const READ_ONLY_DIRECTIVES: &[&str] = &[
    "read only",
    "no edits",
    "no changes",
    "create nothing",
    "change nothing",
    "do not modify",
    "don t modify",
    "do not change",
    "don t change",
    "do not edit",
    "don t edit",
    "do not fix",
    "don t fix",
    "without mutation",
    "without modifying",
    "without changing",
    "without editing",
    "do not run commands",
    "don t run commands",
    "nie zmieniaj",
    "nie edytuj",
];

/// Verbs that ask for a change to workspace files.
const WORKSPACE_MUTATION_DIRECTIVES: &[&str] = &[
    "fix",
    "implement",
    "add",
    "address",
    "apply",
    "update",
    "change",
    "modify",
    "create",
    "delete",
    "remove",
    "rename",
    "resolve",
    "refactor",
    "write",
    "edit",
    "upgrade",
    "bump",
    "finish",
    "finish topic",
    "record",
    "preserve",
    "carry",
    "napraw",
    "zaimplementuj",
    "dodaj",
    "zaktualizuj",
    "zmien",
    "zmień",
    "usun",
    "usuń",
    "przemianuj",
    "zrefaktoryzuj",
];

/// Verbs that ask for an effect beyond workspace files: VCS, builds, deploys, starting work.
const OTHER_MUTATION_DIRECTIVES: &[&str] = &[
    "build",
    "close",
    "commit",
    "deploy",
    "merge",
    "move",
    "open",
    "publish",
    "push",
    "work on",
    "start working on",
    "continue working on",
    "pozamykaj",
    "przenies",
    "przenieś",
    "zmerguj",
    "zacznij",
    "zacznij pracowac nad",
    "zacznij pracować nad",
];

/// Recognize explicit workflow names using the same vocabulary as /test
/// and /build. Free-form prompts are for the model to interpret.
fn names_verification_workflow(clause: &str) -> bool {
    if let Some(target) = ["make sure ", "ensure ", "make "]
        .iter()
        .find_map(|prefix| clause.strip_prefix(prefix))
    {
        let target = target.strip_prefix("that ").unwrap_or(target);
        let target = target.strip_prefix("all ").unwrap_or(target);
        let target = target.strip_prefix("the ").unwrap_or(target);
        return starts_with_command(target, &["tests pass", "checks pass"]);
    }
    let label = if let Some(target) = clause.strip_prefix("run ") {
        let target = target.strip_prefix("the ").unwrap_or(target);
        let name = target.split_whitespace().next().unwrap_or_default();
        name.strip_suffix('s').unwrap_or(name)
    } else {
        clause.split_whitespace().next().unwrap_or_default()
    };
    label == "verify" || crate::verification::VerificationKind::from_label(label).is_some()
}

/// An explicit success assertion creates an evidence obligation regardless
/// of the user's wording. Never run commands based on answer text.
fn claims_passing_tests(response: &str) -> bool {
    unquoted_prose(&without_examples(response))
        .lines()
        .filter(|line| !line.ends_with('?'))
        .map(normalized_words)
        .any(|sentence| {
            let mut words = sentence.split_whitespace();
            let first = words.next();
            let subject = match first {
                Some("all" | "wszystkie") => words.next(),
                _ => first,
            };
            matches!(
                (subject, words.next(), words.next()),
                (Some("tests"), Some("passed"), _)
                    | (Some("tests"), Some("pass"), None)
                    | (Some("testy"), Some("przeszły" | "przeszly"), _)
            )
        })
}

/// Verbs that ask the agent to keep watching or to wait.
const MONITORING_DIRECTIVES: &[&str] = &[
    "monitor",
    "watch",
    "wait",
    "keep watching",
    "follow",
    "obserwuj",
    "poczekaj",
    "czekaj",
];

/// Verbs that ask for an investigation.
const DIAGNOSIS_DIRECTIVES: &[&str] = &[
    "analyze",
    "check",
    "diagnose",
    "inspect",
    "investigate",
    "research",
    "trace",
    "sprawdz",
    "sprawdź",
    "przeanalizuj",
    "zbadaj",
];

/// Other verbs whose effect reaches beyond a read-only answer.
const BROAD_EFFECT_DIRECTIVES: &[&str] = &[
    "ask",
    "delegate",
    "fetch",
    "search the web",
    "browse",
    "download",
    "call",
    "finish it",
    "complete it",
];

/// A bare request to run something.
const GENERIC_ACTION_DIRECTIVES: &[&str] = &["run", "uruchom"];

/// Verbs that ask for a review or an audit.
const REVIEW_DIRECTIVES: &[&str] = &["audit", "review", "przejrzyj", "zrecenzuj"];

/// Verbs that ask only to read.
const INSPECTION_DIRECTIVES: &[&str] = &["read", "grep"];

fn contains_directive_clause(clauses: &[String], commands: &[&str]) -> bool {
    clauses
        .iter()
        .any(|clause| clause_requests_command(clause, commands))
}

/// Recognize a direct assignment like "have a writer update the file".
/// Only a recognized helper followed by a change directive counts.
fn requests_delegated_change(objective: &str) -> bool {
    fn assignment(clause: &str) -> bool {
        let mut words = clause.splitn(4, ' ');
        let (
            Some(verb),
            Some("a" | "an" | "the"),
            Some("writer" | "worker" | "agent" | "subagent"),
            Some(task),
        ) = (words.next(), words.next(), words.next(), words.next())
        else {
            return false;
        };
        let task = match verb {
            "have" => Some(task),
            "ask" => task.strip_prefix("to "),
            _ => None,
        };
        task.is_some_and(|task| clause_requests_command(task, WORKSPACE_MUTATION_DIRECTIVES))
    }

    let clauses = unquoted_prose(objective)
        .lines()
        .map(normalized_words)
        .collect::<Vec<_>>();
    !contains_directive_clause(&clauses, NO_TOOLS_DIRECTIVES)
        && clauses
            .iter()
            .any(|text| directive_matches(text, assignment))
}

fn clause_requests_command(text: &str, commands: &[&str]) -> bool {
    directive_matches(text, |clause| {
        commands.iter().any(|command| {
            clause == *command
                || clause
                    .strip_prefix(command)
                    .and_then(|tail| tail.strip_prefix(' '))
                    .is_some_and(|tail| {
                        !starts_with_command(
                            tail,
                            &["nothing", "no", "not", "neither", "if", "only if"],
                        )
                    })
        })
    })
}

fn directive_matches(text: &str, matches: impl Fn(&str) -> bool) -> bool {
    let text = action_directive(text);
    if starts_with_command(
        text,
        &[
            "if",
            "when",
            "unless",
            "suppose",
            "what",
            "why",
            "how",
            "should i",
            "should we",
        ],
    ) {
        return false;
    }

    let affirmative = |clause: &str| matches(action_directive(clause));
    if affirmative(text) {
        return true;
    }
    [
        " and ",
        " then ",
        " also ",
        " but ",
        " oraz ",
        " potem ",
        " następnie ",
    ]
    .iter()
    .any(|connector| {
        let mut remainder = text;
        while let Some((_, tail)) = remainder.split_once(connector) {
            if affirmative(tail) {
                return true;
            }
            remainder = tail;
        }
        false
    })
}

fn starts_with_command(text: &str, commands: &[&str]) -> bool {
    commands.iter().any(|command| {
        text == *command
            || text.strip_prefix(command).is_some_and(|remainder| {
                remainder.starts_with(' ') && !negated_object(&remainder[1..])
            })
    })
}

/// "create nothing", "change nothing", "zmień nic": the verb is named only
/// to rule it out, so it is not a request for that action.
fn negated_object(remainder: &str) -> bool {
    let object = remainder.split(' ').next().unwrap_or_default();
    matches!(object, "nothing" | "nic")
}

fn contains_any_phrase(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| text.contains(phrase))
}

pub(super) fn supersedes_goal(prompt: &str) -> bool {
    let normalized = normalized_words(prompt);
    let directive = action_directive(&normalized);
    if directive.starts_with("stop the previous task from ") {
        return false;
    }
    starts_with_command(
        directive,
        &[
            "instead do",
            "do this instead",
            "new goal",
            "stop that",
            "stop the previous task",
            "actually do",
            "scratch that",
            "forget that instead",
            "forget that do",
            "do not do that",
            "don t do that",
            "zamiast tego",
            "nowy cel",
            "przestan robic",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_goal_report_distinguishes_negation_and_quoted_examples() {
        for response in [
            "I reviewed README.md. The other three files remain unreviewed.",
            "Two tests are still unverified.",
            "The remaining tasks are unfinished.",
        ] {
            assert!(
                reports_unfinished_goal_work(response, "Review all four files"),
                "{response}"
            );
        }
        for response in [
            "No files remain unreviewed.",
            "Nothing remains unverified.",
            "All requested tests passed; no tests remain untested.",
            "The message `three files remain unreviewed` was an example.",
            "The message \"three files remain unreviewed\" was an example.",
            "> Three files remain unreviewed.\nAll requested files were reviewed.",
            "```text\nThree files remain unreviewed.\n```\nAll files were reviewed.",
            "Three issues remain, but all requested files were reviewed.",
            "Some risks remain unverified after the requested review.",
        ] {
            assert!(
                !reports_unfinished_goal_work(response, "Review all four files"),
                "{response}"
            );
        }
        assert!(!reports_unfinished_goal_work(
            "Three files remain unreviewed.",
            "List the unreviewed files."
        ));
    }

    fn evidence(contract: TaskCompletionContract) -> CompletionDecisionEvidence {
        CompletionDecisionEvidence {
            contract,
            todos: CompletionTodoEvidence::default(),
            action_observed: false,
            workspace_mutated: false,
            plan_mutated: false,
            mutation_declared_unnecessary: false,
            permission_denials: Vec::new(),
            pending_work_started: false,
            verification: CompletionCheckEvidence::NotRequired,
            review: CompletionCheckEvidence::NotRequired,
            pending: CompletionPendingEvidence::default(),
        }
    }

    #[test]
    fn plan_actions_require_plan_evidence_and_preserve_workspace_requirements() {
        let mut plan = evidence(TaskCompletionContract::plan_action());
        plan.action_observed = true;
        assert_eq!(
            completion_gaps(&plan, true),
            vec![CompletionGap::PlanMutationMissing]
        );
        plan.plan_mutated = true;
        assert!(completion_gaps(&plan, true).is_empty());
        let mut coding = evidence(TaskCompletionContract::workspace_action());
        coding.plan_mutated = true;
        assert_eq!(
            completion_gaps(&coding, true),
            vec![CompletionGap::WorkspaceMutationMissing]
        );
        assert_eq!(
            TaskCompletionContract::action()
                .merge(TaskCompletionContract::plan_action())
                .effect,
            CompletionEffectRequirement::PlanMutation
        );
        assert_eq!(
            TaskCompletionContract::workspace_action()
                .merge(TaskCompletionContract::plan_action())
                .effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
    }

    #[test]
    fn missing_or_stale_verification_alone_is_unverified_not_failed() {
        for gap in [
            CompletionGap::VerificationMissing,
            CompletionGap::VerificationStale,
        ] {
            let failure = CompletionGuardFailure::from_gaps(vec![gap]);
            assert_eq!(failure.outcome, CompletionFailureOutcome::Unverified);
            assert!(
                failure
                    .detail
                    .starts_with("Work completed; verification not confirmed.")
            );
            assert!(!failure.detail.contains("rejected"));
            assert_eq!(serde_json::to_value(failure.outcome).unwrap(), "unverified");
        }
    }

    #[test]
    fn unfinished_work_and_failed_checks_are_never_only_unverified() {
        for (gap, outcome) in [
            (
                CompletionGap::PendingTodos(1),
                CompletionFailureOutcome::Failed,
            ),
            (
                CompletionGap::WorkspaceMutationMissing,
                CompletionFailureOutcome::Failed,
            ),
            (
                CompletionGap::ReviewMissing,
                CompletionFailureOutcome::Failed,
            ),
            (
                CompletionGap::VerificationBlocked("failed".into()),
                CompletionFailureOutcome::Blocked,
            ),
        ] {
            let failure =
                CompletionGuardFailure::from_gaps(vec![CompletionGap::VerificationMissing, gap]);
            assert_eq!(failure.outcome, outcome);
            assert!(failure.detail.starts_with("Completion rejected:"));
        }
    }

    #[test]
    fn informational_answer_without_structured_work_is_complete() {
        assert!(
            completion_gaps(&evidence(TaskCompletionContract::informational()), true).is_empty()
        );
    }

    #[test]
    fn bare_continue_infers_action_authority() {
        assert_eq!(
            TaskCompletionContract::inferred("continue"),
            TaskCompletionContract::action()
        );
    }

    #[test]
    fn continuation_inherits_the_active_workspace_contract() {
        let contract = inherited_continuation_contract(
            TaskCompletionContract::workspace_action(),
            Some("Explain the API"),
        );

        assert_eq!(contract, TaskCompletionContract::workspace_action());
    }

    #[test]
    fn restored_continuation_recovers_contract_from_prior_goal() {
        let contract = inherited_continuation_contract(
            TaskCompletionContract::informational(),
            Some("Fix the parser and run tests"),
        );

        assert_eq!(contract.intent, TaskIntent::Mutation);
        assert_eq!(
            contract.effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
        assert!(contract.verification_required);
    }

    #[test]
    fn pending_and_in_progress_todos_prevent_success() {
        let mut evidence = evidence(TaskCompletionContract::workspace_action());
        evidence.todos.pending = 2;
        evidence.todos.in_progress = 1;
        evidence.workspace_mutated = true;

        assert_eq!(
            completion_gaps(&evidence, true),
            vec![
                CompletionGap::PendingTodos(2),
                CompletionGap::InProgressTodos(1)
            ]
        );
    }

    #[test]
    fn report_identifies_open_tasks_only_when_they_explain_the_final_rejection() {
        use crate::completion_report::{
            CompletionReport, CompletionSessionEvidence, CompletionStatus,
        };
        let contract = TaskCompletionContract::workspace_action();
        let attempt = CompletionGuardAttempt {
            ordinal: 1,
            evidence: evidence(contract),
            response_signals: CompletionResponseSignals::default(),
            gaps: vec![
                CompletionGap::PendingTodos(1),
                CompletionGap::InProgressTodos(1),
            ],
        };
        let mut trace = CompletionGuardTrace {
            contract,
            superseded_goals: 0,
            attempts: vec![attempt.clone()],
            disposition: CompletionGuardDisposition::Failed,
        };
        let report = CompletionReport::from_evidence(
            CompletionStatus::Failed,
            Default::default(),
            CompletionSessionEvidence {
                completion_guard: Some(trace.clone()),
                verification: None,
                review: None,
                authorization_decisions: &[],
                usage: Default::default(),
                session_budget: Default::default(),
                budget_exhaustion: None,
            },
        );
        assert_eq!(report.caveats, ["Open tasks prevented completion."]);
        assert!(
            !report
                .render_compact()
                .contains("Open tasks prevented completion.")
        );
        trace.disposition = CompletionGuardDisposition::Continued;
        assert_eq!(trace.failure_message(), None);
        trace.disposition = CompletionGuardDisposition::Failed;
        trace.attempts.push(CompletionGuardAttempt {
            ordinal: 2,
            gaps: vec![],
            ..attempt
        });
        assert_eq!(trace.failure_message(), None);
        trace.attempts[1].gaps = vec![
            CompletionGap::PendingTodos(1),
            CompletionGap::WorkspaceMutationMissing,
        ];
        assert_eq!(
            trace.failure_message(),
            Some("Bonsai could not confirm the requested workspace change.")
        );
        trace.attempts[1]
            .gaps
            .push(CompletionGap::VerificationBlocked("private command".into()));
        trace.disposition = CompletionGuardDisposition::Blocked;
        assert_eq!(trace.failure_message(), None);
        assert_eq!(
            trace.blocker_message(),
            Some("Bonsai could not run the required checks.")
        );
    }

    #[test]
    fn future_tense_prose_never_supplies_missing_action_evidence() {
        let evidence = evidence(TaskCompletionContract::workspace_action());
        let signals = response_signals("I will implement it next.");

        assert!(signals.promises_future_action);
        assert_eq!(
            completion_gaps(&evidence, true),
            vec![CompletionGap::WorkspaceMutationMissing]
        );
    }

    #[test]
    fn explicit_no_change_disposition_satisfies_mutation_contract() {
        let mut evidence = evidence(TaskCompletionContract::workspace_action());
        evidence.mutation_declared_unnecessary =
            response_signals("No change was needed; it is already implemented.")
                .mutation_unnecessary;

        assert!(completion_gaps(&evidence, true).is_empty());
    }

    fn unconfirmed_run(
        kind: crate::verification::VerificationKind,
        command: &str,
    ) -> crate::verification::VerificationRunRecord {
        use crate::verification::{
            VerificationCheck, VerificationCheckStatus, VerificationRunRecord,
            VerificationRunStatus, VerificationTerminalReason,
        };
        let mut run = VerificationRunRecord::running(
            kind,
            &[VerificationCheck {
                name: "check".into(),
                command: command.into(),
            }],
        );
        run.status = VerificationRunStatus::Blocked;
        run.terminal_reason_kind = Some(VerificationTerminalReason::EnvironmentBlocked);
        run.checks[0].status = VerificationCheckStatus::Passed;
        run.checks[0].exit_code = Some(0);
        run
    }

    fn blocked_report(
        required: &crate::verification::VerificationRunRecord,
        latest: &crate::verification::VerificationRunRecord,
    ) -> crate::completion_report::CompletionReport {
        let contract = TaskCompletionContract::verification_action();
        let mut observed = evidence(contract);
        observed.action_observed = true;
        observed.todos.pending = 1;
        observed.verification = Agent::verification_run_evidence(required);
        let trace = CompletionGuardTrace {
            contract,
            superseded_goals: 0,
            attempts: vec![CompletionGuardAttempt {
                ordinal: 1,
                gaps: completion_gaps(&observed, true),
                evidence: observed,
                response_signals: CompletionResponseSignals::default(),
            }],
            disposition: CompletionGuardDisposition::Blocked,
        };
        crate::completion_report::CompletionReport::from_evidence(
            crate::completion_report::CompletionStatus::Blocked,
            Default::default(),
            crate::completion_report::CompletionSessionEvidence {
                completion_guard: Some(trace),
                verification: Some(latest.clone()),
                review: None,
                authorization_decisions: &[],
                usage: Default::default(),
                session_budget: Default::default(),
                budget_exhaustion: None,
            },
        )
    }

    fn restore_report(
        report: &crate::completion_report::CompletionReport,
    ) -> crate::completion_report::CompletionReport {
        crate::completion_report::CompletionReport::from_saved_json(
            &serde_json::to_string(report).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn blocked_verification_keeps_command_results_after_restore() {
        use crate::verification::{VerificationCheckStatus, VerificationKind};
        let message = "A command succeeded, but Bonsai couldn’t confirm which files it checked. Review the inputs and rerun that command.";
        for (kind, command) in [
            (VerificationKind::Test, "python3 -B -m unittest"),
            (VerificationKind::Build, "make dist"),
            (VerificationKind::Test, "sh scripts/private-check.sh"),
        ] {
            let run = unconfirmed_run(kind, command);
            let report = blocked_report(&run, &run);
            let restored = restore_report(&report);
            assert_eq!(restored, report);
            assert_eq!(
                restored.status,
                crate::completion_report::CompletionStatus::Blocked
            );
            assert_eq!(restored.verification.as_ref(), Some(&run));
            assert_eq!(restored.caveats, [message]);
            assert!(
                restored
                    .render_compact()
                    .contains("1/1 passed · final files unverified")
            );
            let trace = restored.completion_guard.unwrap();
            assert_eq!(trace.blocker_message(), Some(message));
            let mut gaps = trace.attempts[0].gaps.clone();
            gaps.insert(0, CompletionGap::PermissionDenied("private".into()));
            assert_eq!(
                CompletionGap::blocker_message(&gaps),
                Some("An action was denied. Check whether the task is complete.")
            );
        }
        let mut run = unconfirmed_run(VerificationKind::Test, "cargo test");
        for (status, code) in [
            (VerificationCheckStatus::Pending, None),
            (VerificationCheckStatus::Passed, None),
            (VerificationCheckStatus::Passed, Some(1)),
            (VerificationCheckStatus::Failed, Some(0)),
        ] {
            run.checks[0].status = status;
            run.checks[0].exit_code = code;
            assert_eq!(
                Agent::verification_run_evidence(&run),
                CompletionCheckEvidence::Blocked("environment_blocked".into())
            );
        }
    }

    #[test]
    fn blocked_verification_keeps_an_earlier_required_blocker_after_restore() {
        use crate::verification::{VerificationCheckStatus, VerificationKind};
        let mut required = unconfirmed_run(VerificationKind::Test, "cargo test");
        required.checks[0].status = VerificationCheckStatus::Pending;
        required.checks[0].exit_code = None;
        let latest = unconfirmed_run(VerificationKind::Build, "cargo build");
        let report = blocked_report(&required, &latest);
        assert_eq!(
            report.caveats,
            [
                "A required check is blocked. Review the results before retrying.",
                "Bonsai could not confirm which files the checks covered."
            ]
        );
        assert_eq!(restore_report(&report), report);
        assert!(
            report
                .render_compact()
                .contains("A required check is blocked.")
        );
        // The inverse ordering must not imply all the commands passed.
        let reversed = blocked_report(&latest, &required);
        assert_eq!(
            reversed.caveats,
            [
                CompletionGap::UNCONFIRMED_MESSAGE,
                "Latest test verification is blocked."
            ]
        );
        assert_eq!(restore_report(&reversed), reversed);

        required.status = crate::verification::VerificationRunStatus::Failed;
        required.terminal_reason_kind = None;
        required.checks[0].status = VerificationCheckStatus::Failed;
        required.checks[0].exit_code = Some(1);
        let failed = blocked_report(&required, &latest);
        assert_eq!(
            failed.caveats,
            [
                "A required check failed.",
                "Bonsai could not confirm which files the checks covered."
            ]
        );
        assert_eq!(restore_report(&failed), failed);
    }

    #[test]
    fn blocked_verification_legacy_warning_cannot_identify_the_guarded_run() {
        use crate::verification::{VerificationCheckStatus, VerificationKind};
        let run = unconfirmed_run(VerificationKind::Test, "cargo test");
        // Older traces used environment_blocked for both an unstarted check
        // and a successful command whose inputs could not be established.
        let mut old = run.clone();
        old.checks[0].status = VerificationCheckStatus::Pending;
        old.checks[0].exit_code = None;
        let mut legacy = blocked_report(&old, &run);
        legacy.caveats = vec![
            "Bonsai could not run the required checks.".into(),
            "One tool call failed or was interrupted.".into(),
            "Bonsai could not confirm which files the checks covered.".into(),
        ];
        let restored = restore_report(&legacy);
        assert_eq!(
            restored.caveats,
            [
                "A required check is blocked. Review the results before retrying.",
                "One tool call failed or was interrupted.",
                "Bonsai could not confirm which files the checks covered."
            ]
        );
        assert_eq!(restored.completion_guard, legacy.completion_guard);
        assert_eq!(restored.status, legacy.status);
        assert_eq!(restored.verification, legacy.verification);
        assert_eq!(restore_report(&restored), restored);

        legacy.verification = Some(old);
        assert_eq!(restore_report(&legacy), legacy);
    }

    #[test]
    fn stale_or_failed_verification_prevents_success() {
        let mut stale = evidence(TaskCompletionContract::verification_action());
        stale.action_observed = true;
        stale.verification = CompletionCheckEvidence::Stale;
        assert_eq!(
            completion_gaps(&stale, true),
            vec![CompletionGap::VerificationStale]
        );

        stale.verification = CompletionCheckEvidence::Blocked("tests_failed".to_string());
        assert_eq!(
            completion_gaps(&stale, true),
            vec![CompletionGap::VerificationBlocked(
                "tests_failed".to_string()
            )]
        );
    }

    #[test]
    fn typed_verification_skip_is_terminal_evidence() {
        let mut evidence = evidence(TaskCompletionContract::verification_action());
        evidence.action_observed = true;
        evidence.verification = CompletionCheckEvidence::Skipped("user_skipped".to_string());
        assert!(completion_gaps(&evidence, true).is_empty());
    }

    #[test]
    fn running_children_and_background_work_prevent_success() {
        let mut evidence = evidence(TaskCompletionContract::action());
        evidence.action_observed = true;
        evidence.pending.subagents = 1;
        evidence.pending.background_tasks = 1;
        evidence.pending.terminals = 1;
        assert_eq!(completion_gaps(&evidence, true).len(), 3);
    }

    #[test]
    fn preexisting_runtime_work_is_ignored_until_this_task_starts_work() {
        let mut evidence = evidence(TaskCompletionContract::informational());
        evidence.pending.background_tasks = 1;
        assert!(completion_gaps(&evidence, true).is_empty());

        evidence.pending_work_started = true;
        assert_eq!(
            completion_gaps(&evidence, true),
            vec![CompletionGap::BackgroundTaskPending(1)]
        );
    }

    /// BACKLOG #5: a live run answered "Without using any tools: … Quote
    /// that line exactly, then create nothing." with no tool calls and was
    /// reported failed ("requested workspace mutation not observed"): the
    /// classifier read "create" and missed both negations.
    #[test]
    fn negated_or_tool_free_requests_demand_no_action() {
        let live = "Without using any tools: does your Environment say you run in an \
                    isolated Git worktree? Quote that line exactly, then create nothing.";
        assert_eq!(
            TaskCompletionContract::inferred(live),
            TaskCompletionContract::informational()
        );
        for prompt in [
            "Quote the README title, then create nothing.",
            "Summarize the diff and change nothing.",
            "Do not use any tools. Fix the typo in your head and tell me.",
            "Bez narzędzi: co robi ten moduł?",
        ] {
            assert_eq!(
                TaskCompletionContract::inferred(prompt).effect,
                CompletionEffectRequirement::None,
                "{prompt}"
            );
        }
        // A real request still is one, with or without "nothing" nearby.
        assert_eq!(
            TaskCompletionContract::inferred("Create the file, nothing else."),
            TaskCompletionContract::workspace_action()
        );
        assert_eq!(
            TaskCompletionContract::inferred("Read the notes, then create a summary file."),
            TaskCompletionContract::workspace_action()
        );
    }

    #[test]
    fn unsupported_test_claims_are_distinct_from_quotes_and_negations() {
        for text in [
            "All tests passed.",
            "Tests passed.",
            "All tests passed. Anything else?",
            "Wszystkie testy przeszły.",
        ] {
            assert!(claims_passing_tests(text), "{text}");
        }
        for text in [
            "Testy nie przeszły.",
            "Czy testy przeszły?",
            "Testy przeszły?",
            "Tests passed?",
            "Tests pass if the fixture is valid.",
            "Tests did not pass.",
            "> All tests passed.",
            "`Tests passed`",
            "\"Wszystkie testy przeszły.\"",
            "```text\nAll tests passed.\n```",
            "Nie uruchamiam testów.",
        ] {
            assert!(!claims_passing_tests(text), "{text}");
        }
    }

    /// Examples that hold fences themselves must neither leak a claim nor
    /// swallow the real one after them.
    #[test]
    fn nested_markdown_examples_do_not_confuse_response_checks() {
        for example in [
            "````markdown\n```text\n{}\n```\n{}\n````",
            "~~~~\n~~~\n{}\n~~~\n~~~~",
            "~~~markdown\n```\n{}\n~~~",
            "```markdown\n~~~\n{}\n```",
            "- Example:\n\n  ```text\n  {}\n  ```",
            "1. ```\n   {}\n   ```",
            "- > {}",
            "> ```\n> {}\n> ```",
            "```text\n``` not a closing fence\n{}\n```",
        ] {
            let claim = example.replace("{}", "All tests passed.");
            assert!(!claims_passing_tests(&claim), "{claim}");
            for after in ["All tests passed.", "Done.\n\n- All tests passed."] {
                let real = format!("{claim}\n\n{after}");
                assert!(claims_passing_tests(&real), "{real}");
            }

            let open = example.replace("{}", "Two tasks remain unfinished.");
            assert!(
                !reports_unfinished_goal_work(&open, "Fix the parser"),
                "{open}"
            );
            let real = format!("{open}\n\nTwo tasks remain unfinished.");
            assert!(
                reports_unfinished_goal_work(&real, "Fix the parser"),
                "{real}"
            );
        }
        assert!(claims_passing_tests(
            "> They asked for it.\nAll tests passed."
        ));
        assert!(claims_passing_tests(
            "1. Fixed it.\n\n    All tests passed."
        ));
    }

    #[test]
    fn inference_separates_semantic_intent_from_required_effects() {
        assert_eq!(
            TaskCompletionContract::inferred("Explain how this module works"),
            TaskCompletionContract::informational()
        );
        assert_eq!(
            TaskCompletionContract::inferred("Fix the parser bug"),
            TaskCompletionContract::workspace_action()
        );
        assert_eq!(
            TaskCompletionContract::inferred("Run the tests"),
            TaskCompletionContract::verification_action()
        );
        assert_eq!(
            TaskCompletionContract::inferred("NO to zacznij 139"),
            TaskCompletionContract::action()
        );
        assert_eq!(
            TaskCompletionContract::inferred("Finish topic A and wait for the next request."),
            TaskCompletionContract::workspace_action()
        );
        assert_eq!(
            TaskCompletionContract::inferred(
                "Carry the release qualification through context pressure and finish README.md."
            ),
            TaskCompletionContract::workspace_action()
        );
        let diagnosis = TaskCompletionContract::inferred("Check the parser state");
        assert_eq!(diagnosis.intent, TaskIntent::Diagnosis);
        assert_eq!(diagnosis.effect, CompletionEffectRequirement::AnyAction);
        assert!(!diagnosis.verification_required);

        let review = TaskCompletionContract::inferred(
            "Review the parser module, but do not modify files or run commands.",
        );
        assert_eq!(review.intent, TaskIntent::Review);
        assert_eq!(review.effect, CompletionEffectRequirement::AnyAction);

        for prompt in [
            "Apply this patch",
            "Address the review findings",
            "Resolve the issue",
            "Upgrade the dependency",
            "Bump serde",
        ] {
            assert_eq!(
                TaskCompletionContract::inferred(prompt).intent,
                TaskIntent::Mutation,
                "{prompt}"
            );
        }

        let monitoring = TaskCompletionContract::inferred("Monitor the deployment");
        assert_eq!(monitoring.intent, TaskIntent::Monitoring);
        assert_eq!(monitoring.effect, CompletionEffectRequirement::AnyAction);

        let execution = TaskCompletionContract::inferred("Run pwd and report the output");
        assert_eq!(execution.intent, TaskIntent::Mutation);
        assert_eq!(execution.effect, CompletionEffectRequirement::AnyAction);
        assert!(!execution.verification_required);
    }

    #[test]
    fn negated_and_quoted_instructions_do_not_require_workspace_mutations() {
        for prompt in [
            "Without using any tools: does your Environment say you run in an isolated Git worktree? Quote that line exactly, then create nothing.",
            "Quote “read the file and create an example” verbatim, then create nothing.",
            "Just answer whether we should change the file and commit.",
            "What would you edit and commit?",
            "If the parser is broken, fix it.",
        ] {
            let contract = TaskCompletionContract::inferred(prompt);
            assert_eq!(contract.intent, TaskIntent::Informational, "{prompt}");
            assert_eq!(
                contract.effect,
                CompletionEffectRequirement::None,
                "{prompt}"
            );
            assert!(!contract.verification_required, "{prompt}");
        }

        let inspection = TaskCompletionContract::inferred(
            "Read calc.py and grep the project for 'def ', then run \x60python3 -c \"import calc; print(calc.add(2, 3))\"\x60 with bash. Don't edit anything.",
        );
        assert_eq!(inspection.intent, TaskIntent::Diagnosis);
        assert_eq!(inspection.effect, CompletionEffectRequirement::AnyAction);

        let attached_excerpt = TaskCompletionContract::inferred("Read @calc.py and summarize it.");
        assert_eq!(attached_excerpt.intent, TaskIntent::Diagnosis);
        assert_eq!(attached_excerpt.effect, CompletionEffectRequirement::None);

        assert_eq!(
            TaskCompletionContract::inferred("Don't edit calc.py. Update README.md.").effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
    }

    #[test]
    fn review_comments_require_edits_only_when_a_fix_entry_is_present() {
        let intro = "Review comments on changes another agent made in session 598 (Session 598); they are in the working tree now. Read each file before you change it. Handle each one:\n- Ask: answer the question; do not edit files for it.\n- Fix: make the change, editing only the file named.\n\n";
        let fix = TaskCompletionContract::inferred(&format!(
            "{intro}1. Fix — c.txt:1\n   Line: \x60c\x60\n   Comment: Change the line to 'cc'."
        ));
        assert_eq!(fix.intent, TaskIntent::Review);
        assert_eq!(fix.effect, CompletionEffectRequirement::WorkspaceMutation);

        let ask = TaskCompletionContract::inferred(&format!(
            "{intro}1. Ask — c.txt:1\n   Comment: Why does it say 'cc'?"
        ));
        assert_eq!(ask.intent, TaskIntent::Review);
        assert_eq!(ask.effect, CompletionEffectRequirement::None);
        assert!(completion_gaps(&evidence(ask), true).is_empty());
    }

    #[test]
    fn compound_requests_keep_mutation_intent_and_verification_evidence() {
        let contract = TaskCompletionContract::inferred(
            "Analyze why the parser fails, then fix it and run tests",
        );

        assert_eq!(contract.intent, TaskIntent::Mutation);
        assert_eq!(
            contract.effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
        assert!(contract.verification_required);

        let build = TaskCompletionContract::inferred("Build the requested integration");
        assert_eq!(build.intent, TaskIntent::Mutation);
        assert_eq!(build.effect, CompletionEffectRequirement::AnyAction);
        assert!(build.verification_required);
    }

    #[test]
    fn steering_merges_intent_without_deriving_it_from_effect_strength() {
        let merged = TaskCompletionContract::workspace_action()
            .merge(TaskCompletionContract::verification_action());

        assert_eq!(merged.intent, TaskIntent::Mutation);
        assert_eq!(
            merged.effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
        assert!(merged.verification_required);
    }

    #[test]
    fn legacy_completion_contracts_default_the_new_intent_field() {
        let contract: TaskCompletionContract = serde_json::from_value(serde_json::json!({
            "goal_kind": "action",
            "effect": "any_action",
            "verification_required": false
        }))
        .unwrap();

        assert_eq!(contract.intent, TaskIntent::Informational);
        assert_eq!(contract.goal_kind, CompletionGoalKind::Action);
    }

    #[test]
    fn additive_and_status_steering_preserve_active_work_and_evidence() {
        let mut state = CompletionGuardState::default();
        state.begin(TaskCompletionContract::workspace_action(), 2, 3);
        state.action_observed = true;
        state.workspace_mutated = true;

        state.merge_steering(
            "Don't forget that we also need docs, and run the tests",
            4,
            5,
        );
        assert_eq!(state.contract.intent, TaskIntent::Mutation);
        assert_eq!(
            state.contract.effect,
            CompletionEffectRequirement::WorkspaceMutation
        );
        assert!(state.contract.verification_required);
        assert!(state.action_observed);
        assert!(state.workspace_mutated);

        state.merge_steering("What is the status?", 6, 7);
        assert_eq!(state.contract.intent, TaskIntent::Mutation);
        assert!(state.contract.verification_required);
        assert!(state.action_observed);
        assert!(state.workspace_mutated);
        assert_eq!(state.superseded_goals, 0);
    }

    #[test]
    fn contradictory_steering_replaces_the_prior_contract() {
        let mut state = CompletionGuardState::default();
        state.begin(TaskCompletionContract::workspace_action(), 2, 3);
        state.pending_work_started = true;
        state.merge_steering("Do not do that; explain the API instead", 4, 5);

        assert_eq!(state.contract, TaskCompletionContract::informational());
        assert!(!state.pending_work_started);
        assert_eq!(state.superseded_goals, 1);
    }

    #[test]
    fn superseding_steering_replaces_the_prior_contract() {
        let mut state = CompletionGuardState::default();
        state.begin(TaskCompletionContract::workspace_action(), 2, 3);
        state.action_observed = true;
        state.merge_steering("Actually do explain the API instead", 4, 5);

        assert_eq!(state.contract, TaskCompletionContract::informational());
        assert!(!state.action_observed);
        assert_eq!(state.superseded_goals, 1);
    }

    #[test]
    fn stop_previous_task_supersedes_but_preventing_failure_does_not() {
        assert!(supersedes_goal("Stop the previous task. Say done."));
        assert!(!supersedes_goal("Stop the previous task from failing."));
    }
}
