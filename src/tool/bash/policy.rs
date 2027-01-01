//! The bash authorization boundary: classify a command's risk, run it through
//! the permission/autonomy gate, prompt the user when the rules say `Ask`, and
//! gate an approved sandbox escape. This is the enforcement floor for command
//! execution — every foreground run passes `authorize_command` (and, when it
//! opts out of the sandbox, `authorize_escape`) before the process spawns.

use std::path::Path;

use anyhow::Result;

use super::BashTool;
use super::command::{CommandAnalysis, analyze_command};
use super::group::GroupAnswer;
use super::planning::{PlanningCommand, PlanningCommandKind};
use super::reach::{Reach, reach};
use super::scratch::with_new_folders;
use super::session::EscapeApproval;
use crate::approval_review::{ReviewKind, ReviewRequest};
use crate::interaction::{
    ApprovalRemedy, EscalationDecision, InteractionOutcome, InteractionStatus, PermissionDecision,
    SandboxAccess, SandboxEscalationKind, unavailable_permission,
};
use crate::permissions::{
    CommandPermissionCheck, Permission, PermissionMatch, PermissionMatchSource,
};
use crate::tool::risk::{
    ApprovalLevel, Confinement, RiskTier, arguments_tier, segment_structural_tier,
};
use crate::tool::{
    ActionEffect, ActionPlan, AuthorizationLedger, AuthorizationVerdict, ToolExecutionContext,
    authorization_verdict,
};

/// Bash's name for the central authorization outcome.
pub(super) type GateVerdict = AuthorizationVerdict;

/// Whether the ordinary command gate should absorb a sandbox-escalation prompt
/// into the same user decision.
pub(super) enum CommandApprovalRequest<'a> {
    CommandOnly(Option<&'a super::family::Family>),
    /// Also only the command, but an earlier approval lets it leave the sandbox.
    EscapedCommand(Option<&'a super::family::Family>),
    CommandAndSandbox,
}

#[derive(Debug)]
pub(super) enum CommandDecision {
    Standard(EscapeApproval),
    Similar(String),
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
    confined_permission_gate(
        permissions,
        analysis,
        exact_approval,
        level,
        Confinement::Open,
    )
}

/// [`permission_gate`] for a command whose process boundary is known.
pub(super) fn confined_permission_gate(
    permissions: &[PermissionMatch],
    analysis: &CommandAnalysis,
    exact_approval: Option<PermissionMatch>,
    level: ApprovalLevel,
    confinement: Confinement,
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
            authorization_verdict(fallback, confinement.classify(analysis), level),
        );
    }
    if let Some(denied) = exact_approval.filter(|approval| approval.permission == Permission::Deny)
    {
        return (denied, GateVerdict::Deny);
    }
    combine_permissions(
        permissions,
        analysis,
        exact_approval,
        level,
        fallback,
        confinement,
    )
}

fn combine_permissions(
    permissions: &[PermissionMatch],
    analysis: &CommandAnalysis,
    exact_approval: Option<PermissionMatch>,
    level: ApprovalLevel,
    fallback: PermissionMatch,
    confinement: Confinement,
) -> (PermissionMatch, GateVerdict) {
    let request_allow = exact_approval.filter(|approval| {
        approval.permission == Permission::Allow && approval.source.is_remembered()
    });
    let mut prompt = exact_approval.filter(|approval| {
        approval.permission == Permission::Ask
            && authorization_verdict(*approval, Confinement::Open.classify(analysis), level)
                == GateVerdict::NeedsPrompt
    });
    let mut remembered_allow = None;
    let mut ordinary_permission = fallback;
    let mut tier = RiskTier::ReadOnly;
    for (command, permission) in analysis.permission_commands().iter().zip(permissions) {
        // A saved "ask" rule keeps asking about code nobody has read.
        let explicit_ask =
            permission.permission == Permission::Ask && permission.source.is_remembered();
        let command_tier = if explicit_ask {
            Confinement::Open.tier_in(analysis, command)
        } else {
            confinement.tier_in(analysis, command)
        };
        tier = tier.max(command_tier);
        // A whole-request approval covers only these exact bytes in this cwd.
        // It cannot suppress a deny, an explicit ask, or the destructive floor.
        let permission = if permission.permission != Permission::Deny && !explicit_ask {
            request_allow.unwrap_or(*permission)
        } else {
            *permission
        };
        let verdict = authorization_verdict(permission, command_tier, level);
        if matches!(verdict, GateVerdict::AutoApproved { .. })
            && request_allow.is_none()
            && segment_structural_tier(analysis, command)
                .is_some_and(|tier| !level.auto_approves(tier))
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

/// Ask about a command whose files are outside the project or protected, unless
/// the user already approved these exact bytes in this directory. As with a
/// redirect to an absolute path, a rule for the program does not cover it.
fn reach_gate(
    (permission, verdict): (PermissionMatch, GateVerdict),
    reach: Option<Reach>,
    exact_approval: Option<PermissionMatch>,
    level: ApprovalLevel,
) -> (PermissionMatch, GateVerdict) {
    let approved = exact_approval.is_some_and(|approval| {
        approval.permission == Permission::Allow && approval.source.is_remembered()
    });
    if let Some(tier) = reach.map(Reach::tier)
        && (!approved || tier == RiskTier::Destructive)
        && !level.auto_approves(tier)
        && matches!(verdict, GateVerdict::AutoApproved { .. })
    {
        return (permission, GateVerdict::NeedsPrompt);
    }
    (permission, verdict)
}

/// A hook execution warning is visible but never fatal. Routed to the caller's
/// sink when a `ToolExecutionContext` is present (the normal run-loop path);
/// falls back to a trace log for the bare `execute()` path (tests, and any
/// direct call with no UI to notify).
pub(super) fn emit_hook_warnings(context: Option<&ToolExecutionContext>, warnings: &[String]) {
    for warning in warnings {
        match context {
            Some(context) => context
                .sink()
                .status(&format!("{} {warning}", crate::hooks::NOTICE_PREFIX)),
            None => tracing::warn!(%warning, "bash hook warning"),
        }
    }
}

/// Keep the permission decision bound to the exact command and directory it covers.
#[derive(Clone, Copy)]
struct PromptContext<'a> {
    cwd: &'a Path,
    command: &'a str,
    origin: Option<&'a str>,
    plan: &'a ActionPlan,
    permission: PermissionMatch,
    level: ApprovalLevel,
    confinement: Confinement,
    reach: Option<Reach>,
    /// The setting that would let this command run unasked, if one would.
    remedy: Option<&'static str>,
    /// The approval reviewer may look at this command first.
    reviewable: bool,
}

/// How risky a command is where it would run.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rating {
    pub(super) tier: RiskTier,
    pub(super) reach: Option<Reach>,
}

/// A command with the reason why it needs approval below it.
pub(super) fn explained(
    command: &str,
    analysis: &CommandAnalysis,
    rated: Rating,
    confinement: Confinement,
    remedy: Option<&'static str>,
) -> String {
    if rated.tier == RiskTier::Destructive {
        let segments = super::command::split_command_segments(command);
        let detail = segments
            .iter()
            .find(|part| {
                confinement.segment_tier(part) == RiskTier::Destructive
                    || arguments_tier(analysis, part) == Some(RiskTier::Destructive)
            })
            .map_or_else(
                || {
                    crate::tool::risk::floor_reason(analysis, analysis.permission_command())
                        .to_owned()
                },
                |part| {
                    let reason = crate::tool::risk::floor_reason(analysis, part);
                    // Name the program, so a chain shows which part asks.
                    crate::tool::risk::program_name(part)
                        .map_or_else(|| reason.to_owned(), |name| format!("{name} · {reason}"))
                },
            );
        let remedy = remedy.map(|r| format!(" · {r}")).unwrap_or_default();
        format!("{command}\nAlways ask · {detail}{remedy}")
    } else if let Some(reach) = rated.reach {
        format!("{command}\nNeeds approval · {}", reach.reason())
    } else {
        command.to_owned()
    }
}

/// Tell the model what to do instead. Without this it often tries to get the
/// same effect with another command.
fn refused(
    refusal: String,
    analysis: &CommandAnalysis,
    confinement: Confinement,
    reach: Option<Reach>,
) -> anyhow::Error {
    // The offline sandbox lets a command work in a temp folder it made.
    let scratch = confinement == Confinement::Offline;
    let advice = if analysis.removes_files() {
        if scratch {
            "Leave these files in place and do not remove them another way. Finish the other work and name them in your final answer. Next time, test in a folder from tmp=$(mktemp -d): the same command may remove it."
        } else {
            "Leave these files in place and do not remove them another way. Finish the other work and name them in your final answer."
        }
    } else if matches!(reach, Some(Reach::RunsOutside | Reach::WritesOutside)) && scratch {
        "Work inside the project, or in a folder that the same command makes with tmp=$(mktemp -d)."
    } else {
        "Do not get the same effect another way. If a narrower command does the job without approval, use it. Otherwise finish the other work and name this step in your final answer."
    };
    anyhow::anyhow!("{refusal}\n{advice}")
}

fn rated_gate(
    check: &CommandPermissionCheck,
    analysis: &CommandAnalysis,
    level: ApprovalLevel,
    confinement: Confinement,
    rated: Rating,
) -> (PermissionMatch, GateVerdict) {
    reach_gate(
        confined_permission_gate(
            &check.permissions,
            analysis,
            check.exact_approval,
            level,
            confinement,
        ),
        rated.reach,
        check.exact_approval,
        level,
    )
}

/// What the rules and the autonomy level say about one command.
pub(super) struct Judgement {
    pub(super) plan: ActionPlan,
    pub(super) permission: PermissionMatch,
    pub(super) level: ApprovalLevel,
    pub(super) confinement: Confinement,
    pub(super) reach: Option<Reach>,
    pub(super) remedy: Option<&'static str>,
    pub(super) reviewable: bool,
    pub(super) verdict: GateVerdict,
}

/// Added to the reason on an always-ask card when only the open network asks.
const BLOCKED_NETWORK_REMEDY: &str = "would not ask with /sandbox net auto";

/// Whether the approval reviewer may decide about a command. It gets only what
/// Balanced runs unasked: that leaves out pushes, deploys, deletions, unread
/// code, and files that are protected or outside the project. A saved rule
/// keeps the command for the user.
fn is_reviewable(
    check: &CommandPermissionCheck,
    analysis: &CommandAnalysis,
    reach: Option<Reach>,
) -> bool {
    let (_, verdict) = permission_gate(
        &check.permissions,
        analysis,
        check.exact_approval,
        ApprovalLevel::Balanced,
    );
    reach.is_none()
        && !check.asks_by_rule()
        && matches!(
            verdict,
            GateVerdict::AutoApproved {
                matched_allow_rule: false,
                ..
            }
        )
}

impl BashTool {
    /// The permission/risk gate: refuse a denied command, run an approved or
    /// under-ceiling one, prompt for the rest. The verdict itself is the pure
    /// [`permission_gate`]; this wrapper owns the threshold
    /// log line, and the interactive prompt.
    pub(super) async fn authorize_command(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        origin: Option<&str>,
        request: CommandApprovalRequest<'_>,
        confinement: Confinement,
    ) -> Result<CommandDecision> {
        let Judgement {
            plan,
            permission,
            level,
            confinement,
            reach,
            remedy,
            reviewable,
            verdict,
        } = self.judge_command(cwd, command, analysis, &request, confinement);
        // A grant for similar commands names no place outside the project.
        let request = match request {
            CommandApprovalRequest::CommandOnly(_) | CommandApprovalRequest::EscapedCommand(_)
                if reach.is_some() =>
            {
                CommandApprovalRequest::CommandOnly(None)
            }
            request => request,
        };
        let prompt = PromptContext {
            cwd,
            command,
            origin,
            plan: &plan,
            permission,
            level,
            confinement,
            reach,
            remedy,
            reviewable,
        };
        self.apply_gate_verdict(analysis, request, prompt, verdict)
            .await
    }

    /// Decide about a command without asking anyone or recording anything.
    pub(super) fn judge_command(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        request: &CommandApprovalRequest<'_>,
        confinement: Confinement,
    ) -> Judgement {
        let configured_level = self.yolo_mode.level();
        let level = self.sandbox.bash_level(configured_level);
        // Below balanced, unread code keeps its one-time prompt.
        let confinement = if level >= ApprovalLevel::Balanced {
            confinement
        } else {
            Confinement::Open
        };
        let stays_confined = matches!(request, CommandApprovalRequest::CommandOnly(_));
        let rating = |confinement| self.rate(cwd, command, analysis, confinement);
        let mut remedy = None;
        let mut reviewable = false;
        let mut rated = rating(confinement);
        let (permission, verdict) = match self.permissions.check_command_detailed(
            cwd,
            command,
            analysis.permission_commands(),
        ) {
            Ok(check) => {
                let gate = |confinement, rated| {
                    let gated = rated_gate(&check, analysis, level, confinement, rated);
                    // Only a rating can be mended, never a rule of the user.
                    if gated.1 == GateVerdict::NeedsPrompt
                        && confinement == Confinement::Offline
                        && !check.asks_by_rule()
                        && let Some(mended) = self.gate_with_new_folders(cwd, command, level)
                    {
                        return mended;
                    }
                    (gated.0, gated.1, rated)
                };
                // What the user could change so that this no longer asks.
                let setting = match confinement {
                    Confinement::Networked => Some(BLOCKED_NETWORK_REMEDY),
                    Confinement::Open if stays_confined && level >= ApprovalLevel::Balanced => {
                        self.sandbox.missing_setting()
                    }
                    Confinement::Open | Confinement::Offline => None,
                };
                let (permission, verdict, used) = gate(confinement, rated);
                if let Some(setting) = setting
                    && !matches!(verdict, GateVerdict::AutoApproved { .. })
                    && matches!(
                        gate(Confinement::Offline, rating(Confinement::Offline)).1,
                        GateVerdict::AutoApproved { .. }
                    )
                {
                    remedy = Some(setting);
                }
                rated = used;
                reviewable = stays_confined && is_reviewable(&check, analysis, rated.reach);
                (permission, verdict)
            }
            Err(denied) => (denied, GateVerdict::Deny),
        };
        let plan = ActionPlan::new("bash", command, [ActionEffect::CodeExecution])
            .with_risk_tier(rated.tier);
        Judgement {
            plan,
            permission,
            level,
            confinement,
            reach: rated.reach,
            remedy,
            reviewable,
            verdict,
        }
    }

    fn rate(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        confinement: Confinement,
    ) -> Rating {
        let reach = reach(
            analysis,
            command,
            cwd,
            &self.canonical_project_root,
            confinement,
        );
        Rating {
            tier: confinement
                .classify(analysis)
                .max(reach.map_or(RiskTier::ReadOnly, Reach::tier)),
            reach,
        }
    }

    /// Judge the request once more with the temp folders it makes written out.
    /// Returns a verdict only if it then runs without a question.
    fn gate_with_new_folders(
        &self,
        cwd: &Path,
        command: &str,
        level: ApprovalLevel,
    ) -> Option<(PermissionMatch, GateVerdict, Rating)> {
        let written_out = with_new_folders(command)?;
        let analysis = analyze_command(&written_out);
        let check = self
            .permissions
            .check_command_detailed(cwd, command, analysis.permission_commands())
            .ok()?;
        let confinement = Confinement::Offline;
        let rated = self.rate(cwd, &written_out, &analysis, confinement);
        let (permission, verdict) = rated_gate(&check, &analysis, level, confinement, rated);
        (!check.asks_by_rule() && matches!(verdict, GateVerdict::AutoApproved { .. }))
            .then_some((permission, verdict, rated))
    }

    /// Whether `command` would run right now without a question. A command that
    /// a rule denies does not run at all.
    pub(super) fn is_unasked(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
        confinement: Confinement,
    ) -> bool {
        let request = CommandApprovalRequest::CommandOnly(None);
        !crate::tool::repair_scope::active()
            && matches!(
                self.judge_command(cwd, command, analysis, &request, confinement)
                    .verdict,
                GateVerdict::AutoApproved { .. }
            )
    }

    async fn apply_gate_verdict(
        &self,
        analysis: &CommandAnalysis,
        request: CommandApprovalRequest<'_>,
        prompt: PromptContext<'_>,
        verdict: GateVerdict,
    ) -> Result<CommandDecision> {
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
                    .await?;
                anyhow::bail!("Command not allowed by permission rules: {command}")
            }
            // Shell processes can write beyond the PR. No saved rule, family
            // approval, reviewer or autonomy level may grant this expansion.
            _ if crate::tool::repair_scope::active() => {
                self.prompt_for_permission(
                    PromptContext {
                        reviewable: false,
                        ..prompt
                    },
                    analysis,
                    None,
                )
                .await
            }
            GateVerdict::AutoApproved {
                tier,
                matched_allow_rule,
            } => {
                tracing::info!(
                    effective_level = level.label(),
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
                    .await?;
                Ok(CommandDecision::Standard(EscapeApproval::None))
            }
            GateVerdict::NeedsPrompt => match request {
                CommandApprovalRequest::CommandOnly(family)
                | CommandApprovalRequest::EscapedCommand(family) => {
                    let family =
                        family.filter(|_| self.family_rules_permit(prompt.cwd, command, analysis));
                    if let Some(family) = family
                        && self.permissions.has_exception(&family.key)
                    {
                        let matched = PermissionMatch {
                            permission: Permission::Allow,
                            source: PermissionMatchSource::Session,
                        };
                        self.authorization_ledger
                            .record(
                                plan,
                                matched,
                                level,
                                "allow",
                                "similar commands in this session",
                            )
                            .await?;
                        return Ok(CommandDecision::Similar(family.key.clone()));
                    }
                    self.prompt_for_permission(prompt, analysis, family).await
                }
                CommandApprovalRequest::CommandAndSandbox => self
                    .prompt_for_command_and_escape(prompt, analysis)
                    .await
                    .map(CommandDecision::Standard),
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
        let permission =
            self.permissions
                .check_command_denials(cwd, command, analysis.permission_commands());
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
                .await?;
            anyhow::bail!("Command not allowed by permission rules: {command}");
        }
        if self.yolo_mode.level() < ApprovalLevel::Balanced || crate::tool::repair_scope::active() {
            self.authorize_command(
                cwd,
                command,
                analysis,
                origin,
                CommandApprovalRequest::CommandOnly(None),
                Confinement::Open,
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
            .await?;
        Ok(())
    }

    /// Prompt the user to approve a command above the current threshold. Keep a family decision distinct through
    /// dispatch so revocation and path changes can stop it after hooks.
    async fn prompt_for_permission(
        &self,
        prompt: PromptContext<'_>,
        analysis: &CommandAnalysis,
        family: Option<&super::family::Family>,
    ) -> Result<CommandDecision> {
        let PromptContext {
            cwd,
            command,
            origin,
            plan,
            permission,
            level,
            confinement,
            reach,
            remedy,
            reviewable,
        } = prompt;
        let rated = Rating {
            tier: plan.tier(),
            reach,
        };
        let grouped =
            self.group_answers
                .take(&self.group_key(cwd, command), rated, confinement, || {
                    super::reach::destinations(analysis, command, cwd)
                });
        if let Some(answer) = grouped {
            return self
                .settle_grouped(prompt, analysis, answer)
                .await
                .map(|()| CommandDecision::Standard(EscapeApproval::None));
        }
        let review = self
            .authorization_ledger
            .review(&self.interaction, || {
                reviewable
                    .then(|| {
                        let text = format!("In {}\n{command}", cwd.display());
                        ReviewRequest::new(ReviewKind::Command, text)
                    })
                    .flatten()
            })
            .await;
        let mut request_command = explained(command, analysis, rated, confinement, remedy);
        review.explain(&mut request_command);
        let scope = if crate::tool::repair_scope::active() {
            request_command.insert_str(0, "PR repair · this command could change other files\n");
            crate::interaction::ApprovalScope::Once
        } else if plan.tier() == RiskTier::Destructive {
            crate::interaction::ApprovalScope::Once
        } else if let Some(family) = family {
            if level.prefers_variants() {
                crate::interaction::ApprovalScope::SuggestedFamily(family.detail)
            } else {
                crate::interaction::ApprovalScope::CommandFamily(family.detail)
            }
        } else {
            crate::interaction::ApprovalScope::ExactCommand
        };
        let origin = origin.map(str::to_string);
        let outcome = match review.outcome() {
            Some(outcome) => Ok(outcome),
            None => {
                self.interaction
                    .request(
                        move |id| crate::interaction::InteractionRequest::Permission {
                            scope,
                            request_id: id,
                            command: request_command,
                            origin,
                        },
                    )
                    .await
            }
        };
        let answer = PermissionAnswer::from_outcome(&outcome);
        if matches!(
            answer,
            PermissionAnswer::Once | PermissionAnswer::Session | PermissionAnswer::Project
        ) {
            self.ensure_not_denied(cwd, command, analysis)?;
        }
        let (decision, reason) = answer.ledger_entry();
        if answer == PermissionAnswer::Similar {
            let Some(family) = family else {
                anyhow::bail!("No matching command family was offered")
            };
            anyhow::ensure!(
                self.family_rules_permit(cwd, command, analysis),
                "Similar-command permission is no longer available"
            );
            self.permissions.remember_exception(
                &family.key,
                None,
                &self.sandbox,
                &self.yolo_mode,
            )?;
            self.authorization_ledger
                .record(
                    plan,
                    permission,
                    level,
                    decision,
                    &review.audit_reason(reason),
                )
                .await?;
            return Ok(CommandDecision::Similar(family.key.clone()));
        }
        let reason = match answer {
            PermissionAnswer::Session
                if self
                    .permissions
                    .allow_command_for_session(cwd, command)
                    .is_err() =>
            {
                "current decision only · saving session rule failed"
            }
            PermissionAnswer::Project => AuthorizationLedger::saved_reason(
                &self.permissions,
                self.permissions
                    .allow_command_for_project(cwd, command)
                    .await,
                reason,
            ),
            PermissionAnswer::DenyProject => AuthorizationLedger::saved_reason(
                &self.permissions,
                self.permissions
                    .set_command_for_project(cwd, command, Permission::Deny)
                    .await,
                reason,
            ),
            _ => reason,
        };
        self.authorization_ledger
            .record(
                plan,
                permission,
                level,
                decision,
                &review.audit_reason(reason),
            )
            .await?;
        match answer.refusal(command) {
            Some(refusal) => Err(refused(refusal, analysis, confinement, reach)),
            None => Ok(CommandDecision::Standard(EscapeApproval::None)),
        }
    }

    /// Carry out what the user said about this command in a prompt for several.
    async fn settle_grouped(
        &self,
        prompt: PromptContext<'_>,
        analysis: &CommandAnalysis,
        answer: GroupAnswer,
    ) -> Result<()> {
        let PromptContext {
            cwd,
            command,
            plan,
            permission,
            level,
            ..
        } = prompt;
        let allowed = answer == GroupAnswer::Allowed;
        let (decision, reason) = match answer {
            GroupAnswer::Allowed => {
                self.ensure_not_denied(cwd, command, analysis)?;
                ("allow", "user allowed once with other commands")
            }
            GroupAnswer::Denied {
                request_id,
                explanation,
                redirected,
            } => {
                crate::interaction::InteractionService::note_grouped_denial(
                    request_id,
                    command,
                    explanation,
                    redirected,
                );
                ("deny", "user denied with other commands")
            }
        };
        self.authorization_ledger
            .record(plan, permission, level, decision, reason)
            .await?;
        if allowed {
            return Ok(());
        }
        let refusal = PermissionAnswer::Deny.refusal(command).unwrap_or_default();
        Err(refused(refusal, analysis, prompt.confinement, prompt.reach))
    }

    pub(super) fn ensure_not_denied(
        &self,
        cwd: &Path,
        command: &str,
        analysis: &CommandAnalysis,
    ) -> Result<()> {
        let permission =
            self.permissions
                .check_command_denials(cwd, command, analysis.permission_commands());
        anyhow::ensure!(
            permission.permission != Permission::Deny,
            "Command permission was revoked"
        );
        Ok(())
    }

    pub(super) fn exception_key(&self, cwd: &Path, resource: &str, description: &str) -> String {
        let id = crate::permissions::fingerprint(
            cwd,
            &format!(
                "{}:{}:{}:{resource}",
                self.sandbox.revision(),
                self.yolo_mode.revision(),
                self.interaction.conversation_revision()
            ),
        );
        let label = format!("{description} in {cwd:?}");
        let clean = crate::util::ansi::strip_terminal_controls(&label);
        format!("bonsai-exception-v1:{id}:{}", crate::redact::redact(&clean))
    }

    pub(super) fn escape_key(&self, cwd: &Path, command: &str) -> String {
        self.exception_key(
            cwd,
            &format!("escape:{command}"),
            &format!("sandbox escape · {command:?}"),
        )
    }

    /// Ask once for both command authorization and a sandbox bypass. The
    /// sandbox prompt's narrower once/session scopes win: combined approvals
    /// are never persisted to the project.
    async fn prompt_for_command_and_escape(
        &self,
        prompt: PromptContext<'_>,
        analysis: &CommandAnalysis,
    ) -> Result<EscapeApproval> {
        let PromptContext {
            cwd,
            command,
            origin,
            plan: command_plan,
            permission,
            level,
            ..
        } = prompt;
        let key = self.escape_key(cwd, command);
        let escape_plan = escape_action_plan(cwd, command);
        let kind = if command_plan.tier() == RiskTier::Destructive {
            SandboxEscalationKind::DestructiveCommandAndSandbox
        } else {
            SandboxEscalationKind::CommandAndSandbox
        };
        let request_command = command.to_string();
        let origin = origin.map(str::to_string);
        let outcome = self
            .interaction
            .request(
                move |id| crate::interaction::InteractionRequest::SandboxEscalation {
                    request_id: id,
                    command: request_command,
                    origin,
                    kind,
                },
            )
            .await;
        let answer = EscapeAnswer::from_outcome(&outcome);
        anyhow::ensure!(
            key == self.escape_key(cwd, command),
            "Policy changed during sandbox approval"
        );
        let approval = answer.approval();
        if approval.is_some() {
            self.ensure_not_denied(cwd, command, analysis)?;
        }
        if approval == Some(EscapeApproval::Session) {
            self.permissions.allow_command_for_session(cwd, command)?;
            self.permissions.remember_exception(
                &key,
                Some((cwd, command)),
                &self.sandbox,
                &self.yolo_mode,
            )?;
        }
        let (decision, reason) = answer.ledger_entry();
        self.authorization_ledger
            .record(command_plan, permission, level, decision, reason)
            .await?;
        match approval {
            Some(approval) => {
                self.authorization_ledger
                    .record(&escape_plan, fallback_permission(), level, decision, reason)
                    .await?;
                Ok(approval)
            }
            None => Err(refused(
                answer.refusal(command).unwrap_or_default(),
                analysis,
                prompt.confinement,
                prompt.reach,
            )),
        }
    }

    /// Process output can justify asking, never silently leaving confinement.
    pub(super) fn escape_requires_prompt(&self, cwd: &Path, command: &str) -> bool {
        !self
            .permissions
            .has_exception(&self.escape_key(cwd, command))
    }

    /// An exact escape and an approved group of variants have distinct keys.
    /// Queued requests recheck both after the user answers the first prompt.
    pub(super) async fn authorize_escape(
        &self,
        prepared: &super::PreparedCommand,
        origin: Option<&str>,
    ) -> Result<EscapeApproval> {
        let cwd = &prepared.cwd;
        let command = &prepared.command;
        let key = self.escape_key(cwd, command);
        let mut family = self.sandbox_family(prepared).await;
        if family
            .as_ref()
            .is_some_and(|f| f.access == SandboxAccess::Network)
            && self
                .confined_failures
                .take(cwd, &format!("network-only:{key}"))
        {
            // A restricted retry still failed. Let the user consider an
            // exact escape without silently broadening the network grant.
            family = None;
        }
        let lock_key = family.as_ref().map_or(&key, |f| &f.grant.key);
        let _guard = self.interaction.approval_lock(lock_key).await;
        anyhow::ensure!(
            key == self.escape_key(cwd, command),
            "Sandbox policy changed while waiting for approval"
        );
        self.ensure_not_denied(cwd, command, &prepared.analysis)?;
        let plan = escape_action_plan(cwd, command);
        let permission = fallback_permission();
        let level = self.yolo_mode.level();
        if self.permissions.has_exception(&key) {
            self.authorization_ledger
                .record(
                    &plan,
                    permission,
                    level,
                    "allow",
                    "cached session sandbox escape",
                )
                .await?;
            return Ok(EscapeApproval::Cached);
        }
        let kind = if let Some(family) = &family {
            self.check_sandbox_family(prepared, family).await?;
            if self.permissions.has_exception(&family.grant.key) {
                return self
                    .record_sandbox_family(
                        prepared,
                        family.access,
                        "matching sandbox variants in this session",
                    )
                    .await;
            }
            SandboxEscalationKind::Family {
                access: family.access,
                detail: family.grant.detail,
            }
        } else {
            SandboxEscalationKind::SandboxOnly
        };
        let request_command = command.to_string();
        let origin = origin.map(str::to_string);
        let outcome = self
            .interaction
            .request(
                move |id| crate::interaction::InteractionRequest::SandboxEscalation {
                    request_id: id,
                    command: request_command,
                    origin,
                    kind,
                },
            )
            .await;
        let answer = EscapeAnswer::from_outcome(&outcome);
        anyhow::ensure!(
            key == self.escape_key(cwd, command),
            "Policy changed during sandbox approval"
        );
        if matches!(
            outcome,
            Ok(InteractionOutcome::SandboxEscalation(
                EscalationDecision::AllowSimilar
            ))
        ) {
            let Some(family) = family else {
                anyhow::bail!("Sandbox variants were not offered");
            };
            self.check_sandbox_family(prepared, &family).await?;
            self.permissions.remember_exception(
                &family.grant.key,
                None,
                &self.sandbox,
                &self.yolo_mode,
            )?;
            return self
                .record_sandbox_family(
                    prepared,
                    family.access,
                    "user allowed sandbox variants for session",
                )
                .await;
        }
        if answer == EscapeAnswer::Session {
            self.ensure_not_denied(cwd, command, &prepared.analysis)?;
            self.permissions
                .remember_exception(&key, None, &self.sandbox, &self.yolo_mode)?;
        }
        let (decision, reason) = answer.sandbox_ledger_entry();
        self.authorization_ledger
            .record(&plan, permission, level, decision, reason)
            .await?;
        answer.sandbox_result(command).map_err(|refusal| {
            refused(
                refusal.to_string(),
                &prepared.analysis,
                Confinement::Open,
                None,
            )
        })
    }

    async fn check_sandbox_family(
        &self,
        prepared: &super::PreparedCommand,
        expected: &super::family::SandboxFamily,
    ) -> Result<()> {
        anyhow::ensure!(
            self.sandbox_family(prepared)
                .await
                .is_some_and(|f| f.grant.key == expected.grant.key),
            "Sandbox variant changed during approval"
        );
        Ok(())
    }

    async fn record_sandbox_family(
        &self,
        prepared: &super::PreparedCommand,
        access: SandboxAccess,
        reason: &'static str,
    ) -> Result<EscapeApproval> {
        let plan = match access {
            SandboxAccess::Outside => escape_action_plan(&prepared.cwd, &prepared.command),
            SandboxAccess::Network => {
                ActionPlan::new("bash.network", &prepared.command, [ActionEffect::Network])
            }
        };
        self.authorization_ledger
            .record(
                &plan,
                fallback_permission(),
                self.yolo_mode.level(),
                "allow",
                reason,
            )
            .await?;
        Ok(EscapeApproval::Similar(access))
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
    Similar,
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
                PermissionDecision::AllowSimilar => Self::Similar,
                PermissionDecision::AllowForProject => Self::Project,
                PermissionDecision::DenyForProject => Self::DenyProject,
                PermissionDecision::Deny => Self::Deny,
                PermissionDecision::AskSeparately => Self::Unexpected,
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
            Self::Similar => ("allow", "user allowed similar commands for session"),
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
            Self::Once | Self::Session | Self::Similar | Self::Project => None,
            Self::DenyProject | Self::Deny | Self::Cancelled => {
                Some(format!("Permission denied by user for command: {command}"))
            }
            Self::Unavailable => Some(unavailable_permission(
                "command",
                command,
                ApprovalRemedy::RoutineWork,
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
                // Only the dedicated sandbox family gate can consume this.
                EscalationDecision::AllowSimilar => Self::Unexpected,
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
            Self::Unavailable => anyhow::bail!(unavailable_permission(
                "command",
                command,
                ApprovalRemedy::LeaveSandbox
            )),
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
            Self::Unavailable => Some(unavailable_permission(
                "command",
                command,
                ApprovalRemedy::LeaveSandbox,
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
    use crate::interaction::refusal_without_approver;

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

    #[tokio::test]
    async fn an_escape_nobody_can_approve_is_final_and_names_no_level() {
        let answer = EscapeAnswer::Unavailable;
        let alone = refusal_without_approver(async { answer.sandbox_result("ls") }).await;
        let combined = refusal_without_approver(async {
            Err::<(), _>(anyhow::anyhow!(answer.refusal("ls").unwrap()))
        })
        .await;
        for (refusal, counted) in [alone, combined] {
            assert!(counted, "{refusal}");
            assert!(
                refusal.contains("No autonomy level allows this"),
                "{refusal}"
            );
            assert!(!refusal.contains("run again with"), "{refusal}");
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
