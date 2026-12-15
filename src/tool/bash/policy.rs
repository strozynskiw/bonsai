//! The bash authorization boundary: classify a command's risk, run it through
//! the permission/autonomy gate, prompt the user when the rules say `Ask`, and
//! gate an approved sandbox escape. This is the enforcement floor for command
//! execution — every foreground run passes `authorize_command` (and, when it
//! opts out of the sandbox, `authorize_escape`) before the process spawns.

use std::path::Path;

use anyhow::Result;

use super::BashTool;
use super::command::CommandAnalysis;
use super::planning::{PlanningCommand, PlanningCommandKind};
use super::session::EscapeApproval;
use crate::interaction::{
    EscalationDecision, InteractionOutcome, InteractionStatus, PermissionDecision,
    SandboxEscalationKind,
};
use crate::permissions::{Permission, PermissionMatch, PermissionMatchSource};
use crate::tool::risk::{
    ApprovalLevel, RiskTier, classify_bash, segment_structural_tier, segment_tier,
};
use crate::tool::{
    ActionEffect, ActionPlan, AuthorizationVerdict, ToolExecutionContext, authorization_verdict,
};

/// Bash's name for the central authorization outcome.
pub(super) type GateVerdict = AuthorizationVerdict;

/// Whether the ordinary command gate should absorb a sandbox-escalation prompt
/// into the same user decision.
pub(super) enum CommandApprovalRequest {
    CommandOnly,
    CommandAndSandbox,
}

/// Decide how the permission/risk gate treats a command, purely from the
/// permission lookup, the risk analysis, and the autonomy level — no I/O, so
/// the policy matrix is unit-testable.
///
/// Each rule is evaluated against its own command's risk before decisions are
/// combined. Otherwise an allow for a harmless sibling could waive the ceiling
/// for an unrelated command. A deny dominates a prompt, which dominates allow.
pub(super) fn permission_gate(
    permissions: &[PermissionMatch],
    analysis: &CommandAnalysis,
    exact_approval: Option<PermissionMatch>,
    level: ApprovalLevel,
) -> (PermissionMatch, GateVerdict) {
    let fallback = PermissionMatch {
        permission: Permission::Ask,
        source: PermissionMatchSource::Fallback,
    };
    if permissions.len() != analysis.permission_commands().len() {
        return (
            PermissionMatch {
                permission: Permission::Deny,
                source: PermissionMatchSource::Unavailable,
            },
            GateVerdict::Deny,
        );
    }
    if permissions.is_empty() {
        return (
            fallback,
            authorization_verdict(fallback, classify_bash(analysis), level),
        );
    }
    if let Some(denied) = exact_approval.filter(|approval| approval.permission == Permission::Deny)
    {
        return (denied, GateVerdict::Deny);
    }
    combine_permissions(permissions, analysis, exact_approval, level, fallback)
}

fn combine_permissions(
    permissions: &[PermissionMatch],
    analysis: &CommandAnalysis,
    exact_approval: Option<PermissionMatch>,
    level: ApprovalLevel,
    fallback: PermissionMatch,
) -> (PermissionMatch, GateVerdict) {
    let request_allow = exact_approval.filter(|approval| {
        approval.permission == Permission::Allow && approval.source.is_remembered()
    });
    let mut prompt = exact_approval.filter(|approval| {
        approval.permission == Permission::Ask
            && authorization_verdict(*approval, classify_bash(analysis), level)
                == GateVerdict::NeedsPrompt
    });
    let mut remembered_allow = None;
    let mut ordinary_permission = fallback;
    let mut tier = RiskTier::ReadOnly;
    for (command, permission) in analysis.permission_commands().iter().zip(permissions) {
        let command_tier = segment_tier(command);
        tier = tier.max(command_tier);
        // A whole-request approval covers only these exact bytes in this cwd.
        // It cannot suppress a deny, an explicit ask, or the destructive floor.
        let permission = if permission.permission != Permission::Deny
            && !(permission.permission == Permission::Ask && permission.source.is_remembered())
        {
            request_allow.unwrap_or(*permission)
        } else {
            *permission
        };
        let verdict = authorization_verdict(permission, command_tier, level);
        if matches!(verdict, GateVerdict::AutoApproved { .. })
            && request_allow.is_none()
            && segment_structural_tier(command).is_some_and(|tier| !level.auto_approves(tier))
        {
            prompt.get_or_insert(permission);
            continue;
        }
        match verdict {
            GateVerdict::Deny => return (permission, GateVerdict::Deny),
            GateVerdict::NeedsPrompt => {
                prompt.get_or_insert(permission);
            }
            GateVerdict::AutoApproved {
                matched_allow_rule: true,
                ..
            } => {
                remembered_allow = Some(permission);
            }
            GateVerdict::AutoApproved { .. } => ordinary_permission = permission,
        }
    }
    if let Some(permission) = prompt {
        return (permission, GateVerdict::NeedsPrompt);
    }
    (
        remembered_allow.unwrap_or(ordinary_permission),
        GateVerdict::AutoApproved {
            tier,
            matched_allow_rule: remembered_allow.is_some(),
        },
    )
}

/// A hook execution warning is visible but never fatal. Routed to the caller's
/// sink when a `ToolExecutionContext` is present (the normal run-loop path);
/// falls back to a trace log for the bare `execute()` path (tests, and any
/// direct call with no UI to notify).
pub(super) fn emit_hook_warnings(context: Option<&ToolExecutionContext>, warnings: &[String]) {
    for warning in warnings {
        match context {
            Some(context) => context.sink().status(&format!("[hooks] {warning}")),
            None => tracing::warn!(%warning, "bash hook warning"),
        }
    }
}

/// Keep the permission decision bound to the exact command and directory it covers.
struct PromptContext<'a> {
    cwd: &'a Path,
    command: &'a str,
    origin: Option<&'a str>,
    plan: &'a ActionPlan,
    permission: PermissionMatch,
    level: ApprovalLevel,
}

impl BashTool {
    /// The permission/risk gate: refuse a denied command, run an approved or
    /// under-ceiling one, prompt for the rest. The verdict itself is the pure
    /// [`permission_gate`]; this wrapper owns the yolo bypass, the threshold
    /// log line, and the interactive prompt.
    pub(super) async fn authorize_command(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        origin: Option<&str>,
        request: CommandApprovalRequest,
    ) -> Result<EscapeApproval> {
        let tier = classify_bash(analysis);
        let plan =
            ActionPlan::new("bash", command, [ActionEffect::CodeExecution]).with_risk_tier(tier);
        let configured_level = self.yolo_mode.level();
        if self.yolo_mode.is_enabled() {
            let permission = self
                .permissions
                .check_all_detailed(analysis.permission_commands());
            self.authorization_ledger
                .record(&plan, permission, configured_level, "allow", "yolo bypass")
                .await;
            return Ok(EscapeApproval::None);
        }
        let level = if configured_level == ApprovalLevel::AutoAccept && !self.sandbox.is_active() {
            // AutoAccept's high-risk tier is only meaningful with an actual OS
            // confinement boundary. Without one, retain Balanced's routine
            // build/verify loop but force high-risk effects back through a
            // prompt instead of running them unconfined.
            tracing::warn!(
                command = analysis.permission_command(),
                "sandbox unavailable; lowering auto-accept command ceiling to balanced"
            );
            ApprovalLevel::Balanced
        } else {
            configured_level
        };
        let (permission, verdict) = match self.permissions.check_command_detailed(
            cwd,
            command,
            analysis.permission_commands(),
        ) {
            Ok(check) => permission_gate(&check.permissions, analysis, check.exact_approval, level),
            Err(denied) => (denied, GateVerdict::Deny),
        };
        let prompt = PromptContext {
            cwd,
            command,
            origin,
            plan: &plan,
            permission,
            level,
        };
        self.apply_gate_verdict(analysis, request, prompt, verdict)
            .await
    }

    async fn apply_gate_verdict(
        &self,
        analysis: &CommandAnalysis,
        request: CommandApprovalRequest,
        prompt: PromptContext<'_>,
        verdict: GateVerdict,
    ) -> Result<EscapeApproval> {
        let PromptContext {
            plan,
            permission,
            level,
            command,
            ..
        } = prompt;
        match verdict {
            GateVerdict::Deny => {
                self.authorization_ledger
                    .record(plan, permission, level, "deny", "matching deny rule")
                    .await;
                anyhow::bail!("Command not allowed by permission rules: {command}")
            }
            GateVerdict::AutoApproved {
                tier,
                matched_allow_rule,
            } => {
                tracing::info!(
                    command = analysis.permission_command(),
                    tier = tier.label(),
                    reason = if matched_allow_rule {
                        "matching allow rule"
                    } else {
                        "autonomy threshold"
                    },
                    "bash command auto-approved"
                );
                self.authorization_ledger
                    .record(
                        plan,
                        permission,
                        level,
                        "allow",
                        if matched_allow_rule {
                            "matching allow rule"
                        } else {
                            "autonomy ceiling"
                        },
                    )
                    .await;
                Ok(EscapeApproval::None)
            }
            GateVerdict::NeedsPrompt => match request {
                CommandApprovalRequest::CommandOnly => {
                    self.prompt_for_permission(prompt, analysis).await?;
                    Ok(EscapeApproval::None)
                }
                CommandApprovalRequest::CommandAndSandbox => {
                    self.prompt_for_command_and_escape(prompt).await
                }
            },
        }
    }

    /// Authorize the independently parsed planning-mode shell capability. The
    /// scope is fail-closed before this method is reached; here we preserve the
    /// user's explicit deny rules while allowing approved collaboration work at
    /// Balanced without an interaction prompt.
    pub(super) async fn authorize_planning_command(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        planning: &PlanningCommand,
        origin: Option<&str>,
    ) -> Result<()> {
        let permission = self
            .permissions
            .check_all_detailed(analysis.permission_commands());
        if permission.permission == Permission::Deny {
            let plan = planning_action_plan(command, planning);
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    self.yolo_mode.level(),
                    "deny",
                    "matching deny rule",
                )
                .await;
            anyhow::bail!("Command not allowed by permission rules: {command}");
        }
        if self.yolo_mode.level() < ApprovalLevel::Balanced {
            self.authorize_command(
                cwd,
                command,
                analysis,
                origin,
                CommandApprovalRequest::CommandOnly,
            )
            .await?;
            return Ok(());
        }
        let plan = planning_action_plan(command, planning);
        self.authorization_ledger
            .record(
                &plan,
                permission,
                self.yolo_mode.level(),
                "allow",
                "planning capability",
            )
            .await;
        Ok(())
    }

    /// Prompt the user to approve a command the rules marked `Ask` (and that the
    /// level didn't auto-approve, including a destructive command an allow rule
    /// would otherwise have run). Returns `Ok(())` when the command may proceed
    /// and an error when the user — or noninteractive mode — declines.
    async fn prompt_for_permission(
        &self,
        prompt: PromptContext<'_>,
        analysis: &CommandAnalysis,
    ) -> Result<()> {
        let PromptContext {
            cwd,
            command,
            origin,
            plan,
            permission,
            level,
        } = prompt;
        let request_command = command.to_string();
        let origin = origin.map(str::to_string);
        let outcome = self
            .interaction
            .request(
                move |id| crate::interaction::InteractionRequest::Permission {
                    request_id: id,
                    command: request_command,
                    origin,
                },
            )
            .await;
        let answer = PermissionAnswer::from_outcome(&outcome);
        self.remember_permission_answer(cwd, command, analysis, answer)
            .await;
        let (decision, reason) = answer.ledger_entry();
        self.authorization_ledger
            .record(plan, permission, level, decision, reason)
            .await;
        match answer.refusal(command) {
            Some(refusal) => Err(anyhow::anyhow!(refusal)),
            None => Ok(()),
        }
    }

    /// Persists the rule a session/project answer asks for. A failure to
    /// remember is logged, never fatal: the answer for this run still stands.
    async fn remember_permission_answer(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        answer: PermissionAnswer,
    ) {
        match answer {
            PermissionAnswer::Session => {
                if let Err(error) = self.permissions.allow_command_for_session(cwd, command) {
                    tracing::warn!(%error, "command approved once but session approval could not be remembered");
                }
            }
            PermissionAnswer::Project => {
                if let Err(err) = self
                    .permissions
                    .allow_command_for_project(cwd, command)
                    .await
                {
                    tracing::warn!(
                        command = analysis.permission_command(),
                        %err,
                        "failed to persist project permission rule"
                    );
                }
            }
            PermissionAnswer::DenyProject => {
                if let Err(err) = self
                    .permissions
                    .deny_for_project(analysis.permission_command())
                    .await
                {
                    tracing::warn!(
                        command = analysis.permission_command(),
                        %err,
                        "failed to persist project deny rule"
                    );
                }
            }
            _ => {}
        }
    }

    /// Ask once for both command authorization and a sandbox bypass. The
    /// sandbox prompt's narrower once/session scopes win: combined approvals
    /// are never persisted to the project.
    async fn prompt_for_command_and_escape(
        &self,
        prompt: PromptContext<'_>,
    ) -> Result<EscapeApproval> {
        let PromptContext {
            cwd,
            command,
            origin,
            plan: command_plan,
            permission,
            level,
        } = prompt;
        let escape_plan = escape_action_plan(cwd, command);
        let request_command = command.to_string();
        let origin = origin.map(str::to_string);
        let outcome = self
            .interaction
            .request(
                move |id| crate::interaction::InteractionRequest::SandboxEscalation {
                    request_id: id,
                    command: request_command,
                    origin,
                    kind: SandboxEscalationKind::CommandAndSandbox,
                },
            )
            .await;
        let answer = EscapeAnswer::from_outcome(&outcome);
        let approval = answer.approval();
        if approval == Some(EscapeApproval::Session) {
            if let Err(error) = self.permissions.allow_command_for_session(cwd, command) {
                tracing::warn!(%error, "command approved once but session approval could not be remembered");
            }
            self.escape_grants.grant(cwd, command);
        }
        let (decision, reason) = answer.ledger_entry();
        self.authorization_ledger
            .record(command_plan, permission, level, decision, reason)
            .await;
        match approval {
            Some(approval) => {
                self.authorization_ledger
                    .record(&escape_plan, fallback_permission(), level, decision, reason)
                    .await;
                Ok(approval)
            }
            None => Err(anyhow::anyhow!(answer.refusal(command).unwrap_or_default())),
        }
    }

    /// Whether an escape still needs a user prompt. Automatic approval is
    /// narrower than ordinary command auto-approval: the exact command must
    /// already have failed under confinement, the session must be interactive,
    /// the action must be no riskier than medium, and the user must have
    /// selected an explicitly auto-accepting autonomy level.
    pub(super) fn escape_requires_prompt(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
    ) -> bool {
        if self.escape_grants.is_granted(cwd, command) {
            return false;
        }
        let level = self.yolo_mode.level();
        let auto_accepts_safe_retry =
            matches!(level, ApprovalLevel::AutoAccept | ApprovalLevel::Yolo)
                && classify_bash(analysis) <= RiskTier::Medium
                && self.confined_failures.contains(cwd, command)
                && !self.interaction.is_noninteractive();
        !auto_accepts_safe_retry
    }

    /// Prompt the user to run `command` (resolved to run in `cwd`) OUTSIDE the
    /// active sandbox. Mirrors [`prompt_for_permission`](Self::prompt_for_permission):
    /// fail-closed, and a `Deny` aborts the command rather than silently running
    /// confined (which the model expects to fail). A prior session grant for the
    /// exact `(cwd, command)` pair skips the prompt and reports
    /// [`EscapeApproval::Cached`].
    pub(super) async fn authorize_escape(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        origin: Option<&str>,
    ) -> Result<EscapeApproval> {
        let plan = escape_action_plan(cwd, command);
        let permission = fallback_permission();
        let level = self.yolo_mode.level();
        if self.escape_grants.is_granted(cwd, command) {
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    level,
                    "allow",
                    "cached session sandbox escape",
                )
                .await;
            return Ok(EscapeApproval::Cached);
        }
        if !self.escape_requires_prompt(cwd, command, analysis) {
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    level,
                    "allow",
                    "automatic safe sandbox retry",
                )
                .await;
            return Ok(EscapeApproval::Automatic);
        }
        let request_command = command.to_string();
        let origin = origin.map(str::to_string);
        let outcome = self
            .interaction
            .request(
                move |id| crate::interaction::InteractionRequest::SandboxEscalation {
                    request_id: id,
                    command: request_command,
                    origin,
                    kind: SandboxEscalationKind::SandboxOnly,
                },
            )
            .await;
        let answer = EscapeAnswer::from_outcome(&outcome);
        if answer == EscapeAnswer::Session {
            self.escape_grants.grant(cwd, command);
        }
        let (decision, reason) = answer.sandbox_ledger_entry();
        self.authorization_ledger
            .record(&plan, permission, level, decision, reason)
            .await;
        answer.sandbox_result(command)
    }
}

fn escape_action_plan(cwd: &Path, command: &str) -> ActionPlan {
    ActionPlan::new(
        "bash.escape",
        format!("{}: {command}", cwd.display()),
        [ActionEffect::ExternalWrite, ActionEffect::Network],
    )
}

fn fallback_permission() -> PermissionMatch {
    PermissionMatch {
        permission: Permission::Ask,
        source: PermissionMatchSource::Fallback,
    }
}

fn planning_action_plan(command: &str, planning: &PlanningCommand) -> ActionPlan {
    let effects = match planning.kind() {
        PlanningCommandKind::LocalRead => vec![ActionEffect::Read],
        PlanningCommandKind::CollaborationRead => vec![ActionEffect::Read, ActionEffect::Network],
        PlanningCommandKind::CollaborationWrite => {
            vec![ActionEffect::Network, ActionEffect::RemoteWrite]
        }
    };
    ActionPlan::new("bash.planning", command, effects)
}

/// What the user's answer to a command permission prompt means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionAnswer {
    Once,
    Session,
    Project,
    DenyProject,
    Deny,
    Unavailable,
    Cancelled,
    Unexpected,
}

impl PermissionAnswer {
    fn from_outcome(outcome: &Result<InteractionOutcome, InteractionStatus>) -> Self {
        match outcome {
            Ok(InteractionOutcome::Permission(decision)) => match decision {
                PermissionDecision::AllowOnce => Self::Once,
                PermissionDecision::AllowMatching => Self::Session,
                PermissionDecision::AllowForProject => Self::Project,
                PermissionDecision::DenyForProject => Self::DenyProject,
                PermissionDecision::Deny => Self::Deny,
            },
            Err(InteractionStatus::Noninteractive) => Self::Unavailable,
            Err(InteractionStatus::Cancelled) => Self::Cancelled,
            Ok(_) => Self::Unexpected,
        }
    }

    /// The authorization-ledger decision and reason for this answer.
    fn ledger_entry(self) -> (&'static str, &'static str) {
        match self {
            Self::Once => ("allow", "user allowed once"),
            Self::Session => ("allow", "user allowed for session"),
            Self::Project => ("allow", "user allowed for project"),
            Self::DenyProject => ("deny", "user denied for project"),
            Self::Deny => ("deny", "user denied"),
            Self::Unavailable => ("deny", "prompt unavailable"),
            Self::Cancelled => ("deny", "prompt cancelled"),
            Self::Unexpected => ("deny", "unexpected prompt response"),
        }
    }

    /// The error shown to the model when the command may not run.
    fn refusal(self, command: &str) -> Option<String> {
        match self {
            Self::Once | Self::Session | Self::Project => None,
            Self::DenyProject | Self::Deny | Self::Cancelled => {
                Some(format!("Permission denied by user for command: {command}"))
            }
            Self::Unavailable => Some(format!(
                "Permission prompt unavailable in noninteractive mode for command: {command}. Use --autonomy <level>, BONSAI_AUTONOMY, or add a project allow rule in the TUI."
            )),
            Self::Unexpected => Some(format!(
                "Permission prompt received an unexpected response for command: {command}"
            )),
        }
    }
}

/// What the user's answer to a combined command + sandbox-escape prompt means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeAnswer {
    Once,
    Session,
    Deny,
    Unavailable,
    Cancelled,
    Unexpected,
}

impl EscapeAnswer {
    fn from_outcome(outcome: &Result<InteractionOutcome, InteractionStatus>) -> Self {
        match outcome {
            Ok(InteractionOutcome::SandboxEscalation(decision)) => match decision {
                EscalationDecision::AllowOnce => Self::Once,
                EscalationDecision::AllowForSession => Self::Session,
                EscalationDecision::Deny => Self::Deny,
            },
            Err(InteractionStatus::Noninteractive) => Self::Unavailable,
            Err(InteractionStatus::Cancelled) => Self::Cancelled,
            Ok(_) => Self::Unexpected,
        }
    }

    fn approval(self) -> Option<EscapeApproval> {
        match self {
            Self::Once => Some(EscapeApproval::Once),
            Self::Session => Some(EscapeApproval::Session),
            _ => None,
        }
    }

    fn sandbox_ledger_entry(self) -> (&'static str, &'static str) {
        match self {
            Self::Once => ("allow", "user allowed once"),
            Self::Session => ("allow", "user allowed for session"),
            Self::Deny => ("deny", "user denied"),
            Self::Unavailable => ("deny", "prompt unavailable"),
            Self::Cancelled => ("deny", "prompt cancelled"),
            Self::Unexpected => ("deny", "unexpected prompt response"),
        }
    }

    fn sandbox_result(self, command: &str) -> Result<EscapeApproval> {
        match self {
            Self::Once => Ok(EscapeApproval::Once),
            Self::Session => Ok(EscapeApproval::Session),
            Self::Deny => anyhow::bail!("Sandbox escape denied by user for command: {command}"),
            Self::Unavailable => anyhow::bail!(
                "Sandbox escape prompt unavailable in noninteractive mode for command: {command}"
            ),
            Self::Cancelled => {
                anyhow::bail!("Sandbox escape denied (prompt cancelled) for command: {command}")
            }
            Self::Unexpected => anyhow::bail!(
                "Sandbox escape prompt received an unexpected response for command: {command}"
            ),
        }
    }

    /// The authorization-ledger decision and reason for this answer.
    fn ledger_entry(self) -> (&'static str, &'static str) {
        match self {
            Self::Once => ("allow", "user allowed command and sandbox escape once"),
            Self::Session => (
                "allow",
                "user allowed command and sandbox escape for session",
            ),
            Self::Deny => ("deny", "user denied command and sandbox escape"),
            Self::Unavailable => ("deny", "combined prompt unavailable"),
            Self::Cancelled => ("deny", "combined prompt cancelled"),
            Self::Unexpected => ("deny", "unexpected combined prompt response"),
        }
    }

    /// The error shown to the model when the command may not run.
    fn refusal(self, command: &str) -> Option<String> {
        match self {
            Self::Once | Self::Session => None,
            Self::Deny => Some(format!(
                "Command and sandbox escape denied by user for command: {command}"
            )),
            Self::Unavailable => Some(format!(
                "Command and sandbox escape prompt unavailable in noninteractive mode for command: {command}"
            )),
            Self::Cancelled => Some(format!(
                "Command and sandbox escape denied (prompt cancelled) for command: {command}"
            )),
            Self::Unexpected => Some(format!(
                "Command and sandbox escape prompt received an unexpected response for command: {command}"
            )),
        }
    }
}

#[cfg(test)]
mod answer_tests {
    use super::*;

    #[test]
    fn permission_answers_allow_only_the_allow_decisions() {
        let allowed = [
            PermissionDecision::AllowOnce,
            PermissionDecision::AllowMatching,
            PermissionDecision::AllowForProject,
        ];
        for decision in allowed {
            let answer =
                PermissionAnswer::from_outcome(&Ok(InteractionOutcome::Permission(decision)));
            assert_eq!(answer.ledger_entry().0, "allow");
            assert!(answer.refusal("ls").is_none());
        }
        for outcome in [
            Ok(InteractionOutcome::Permission(PermissionDecision::Deny)),
            Ok(InteractionOutcome::Permission(
                PermissionDecision::DenyForProject,
            )),
            Ok(InteractionOutcome::SandboxEscalation(
                EscalationDecision::AllowOnce,
            )),
            Err(InteractionStatus::Noninteractive),
            Err(InteractionStatus::Cancelled),
        ] {
            let answer = PermissionAnswer::from_outcome(&outcome);
            assert_eq!(answer.ledger_entry().0, "deny");
            assert!(answer.refusal("ls").is_some_and(|text| text.contains("ls")));
        }
    }

    #[test]
    fn escape_answers_grant_once_or_session_and_refuse_the_rest() {
        let once = EscapeAnswer::from_outcome(&Ok(InteractionOutcome::SandboxEscalation(
            EscalationDecision::AllowOnce,
        )));
        assert_eq!(once.approval(), Some(EscapeApproval::Once));
        let session = EscapeAnswer::from_outcome(&Ok(InteractionOutcome::SandboxEscalation(
            EscalationDecision::AllowForSession,
        )));
        assert_eq!(session.approval(), Some(EscapeApproval::Session));
        for outcome in [
            Ok(InteractionOutcome::SandboxEscalation(
                EscalationDecision::Deny,
            )),
            Ok(InteractionOutcome::Permission(
                PermissionDecision::AllowOnce,
            )),
            Err(InteractionStatus::Noninteractive),
            Err(InteractionStatus::Cancelled),
        ] {
            let answer = EscapeAnswer::from_outcome(&outcome);
            assert_eq!(answer.approval(), None);
            assert_eq!(answer.ledger_entry().0, "deny");
            assert!(answer.refusal("ls").is_some());
        }
    }
}
