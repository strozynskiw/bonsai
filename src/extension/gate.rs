//! The generic extension permission gate. Placement: inside the
//! extension tool adapter (e.g. `McpTool::execute`), not a branch in
//! `run_loop::execute_single_tool_call` — dispatch has no permission/
//! interaction handles, and bash/WebFetch already establish self-gating at
//! the tool's choke point. Since every extension tool is constructed through
//! one adapter, this is still the single generic gate the roadmap asks for.

use std::sync::Arc;

use crate::config::{Capability, DeclaredCapabilities};
use crate::interaction::{
    InteractionOutcome, InteractionRequest, InteractionService, InteractionStatus,
    PermissionDecision,
};
use crate::permissions::{PermissionManager, PermissionMatch};
use crate::tool::{
    ActionEffect, ActionPlan, ApprovalLevel, AuthorizationLedger, AuthorizationVerdict, RiskTier,
    authorization_verdict,
};
use crate::yolo::YoloMode;

use super::capabilities::capability_labels;

/// Extension-facing name for the shared authorization outcome.
pub(crate) type GateVerdict = AuthorizationVerdict;

/// Pure, unit-testable — the extension analog of bash's `permission_gate`.
pub(crate) fn extension_gate(
    permission: PermissionMatch,
    tier: RiskTier,
    level: ApprovalLevel,
) -> GateVerdict {
    authorization_verdict(permission, tier, level)
}

/// Fail-closed authorization for namespaced extension tool calls (MCP tools
/// and hooks, which reuse the same rule `kind` under their own `hook.<name>`
/// pattern namespace). One instance is shared across every extension
/// tool, mirroring `WebFetchTool`'s domain gate.
pub(crate) struct ExtensionGate {
    permissions: PermissionManager,
    interaction: Arc<InteractionService>,
    yolo: YoloMode,
    authorization_ledger: AuthorizationLedger,
}

#[derive(Debug, Clone, Copy)]
struct PendingAuthorization<'a> {
    plan: &'a ActionPlan,
    permission: PermissionMatch,
    level: ApprovalLevel,
}

impl ExtensionGate {
    pub(crate) fn new(
        permissions: PermissionManager,
        interaction: Arc<InteractionService>,
        yolo: YoloMode,
        authorization_ledger: AuthorizationLedger,
    ) -> Self {
        Self {
            permissions,
            interaction,
            yolo,
            authorization_ledger,
        }
    }

    /// Where this gate asks the user, for questions that belong to a call it
    /// already allowed.
    pub(crate) fn interaction(&self) -> &Arc<InteractionService> {
        &self.interaction
    }

    /// Authorize one call to the extension tool identified by `display_id`
    /// (e.g. `"mcp.github.create_issue"`). `server` names the owning
    /// extension for the prompt; `args_preview` is a short, pre-redacted
    /// first-line preview of the call's arguments.
    pub(crate) async fn authorize(
        &self,
        display_id: &str,
        grant_key: &str,
        server: &str,
        capabilities: &DeclaredCapabilities,
        args_preview: &str,
    ) -> anyhow::Result<()> {
        let _guard = self.interaction.approval_lock(grant_key).await;
        let permission = self.permissions.check_one_detailed(grant_key);
        let tier = capabilities.risk_tier();
        let level = self.yolo.level();
        let plan = ActionPlan::new(
            "mcp",
            format!("{display_id}: {args_preview}"),
            capability_effects(capabilities),
        )
        .with_risk_tier(tier);
        match extension_gate(permission, tier, level) {
            GateVerdict::Deny => {
                self.authorization_ledger
                    .record(&plan, permission, level, "deny", "matching deny rule")
                    .await?;
                anyhow::bail!("Extension tool '{display_id}' is blocked by a permission rule.")
            }
            GateVerdict::AutoApproved {
                matched_allow_rule, ..
            } => {
                self.authorization_ledger
                    .record(
                        &plan,
                        permission,
                        level,
                        "allow",
                        if matched_allow_rule {
                            "allow rule and autonomy ceiling"
                        } else {
                            "autonomy ceiling"
                        },
                    )
                    .await?;
                Ok(())
            }
            GateVerdict::NeedsPrompt => {
                self.prompt(
                    display_id,
                    grant_key,
                    server,
                    capabilities,
                    args_preview,
                    PendingAuthorization {
                        plan: &plan,
                        permission,
                        level,
                    },
                )
                .await
            }
        }
    }

    async fn prompt(
        &self,
        display_id: &str,
        grant_key: &str,
        server: &str,
        capabilities: &DeclaredCapabilities,
        args_preview: &str,
        authorization: PendingAuthorization<'_>,
    ) -> anyhow::Result<()> {
        let id = display_id.to_string();
        let server = server.to_string();
        let capability_list = capability_labels(&capabilities.capabilities);
        let preview = args_preview.to_string();
        let build = move |request_id| InteractionRequest::ExtensionTool {
            request_id,
            id,
            server,
            capabilities: capability_list,
            args_preview: preview,
        };
        let response = self.interaction.request(build).await;
        self.resolve_permission(display_id, grant_key, authorization, response)
            .await
    }
    async fn resolve_permission(
        &self,
        display_id: &str,
        grant_key: &str,
        authorization: PendingAuthorization<'_>,
        response: Result<InteractionOutcome, InteractionStatus>,
    ) -> anyhow::Result<()> {
        let PendingAuthorization {
            plan,
            permission,
            level,
        } = authorization;
        let (reason, result) = match response {
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowOnce)) => {
                ("user allowed once", Ok(()))
            }
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowMatching)) => {
                self.permissions.allow_for_session(grant_key);
                ("user allowed for session", Ok(()))
            }
            Ok(InteractionOutcome::Permission(PermissionDecision::AllowForProject)) => {
                let saved = self.permissions.allow_for_project(grant_key).await;
                let reason = AuthorizationLedger::saved_reason(
                    &self.permissions,
                    saved,
                    "user allowed for project",
                );
                (reason, Ok(()))
            }
            Ok(InteractionOutcome::Permission(PermissionDecision::DenyForProject)) => {
                let saved = self.permissions.deny_for_project(grant_key).await;
                let reason = AuthorizationLedger::saved_reason(
                    &self.permissions,
                    saved,
                    "user denied for project",
                );
                (
                    reason,
                    Err(anyhow::anyhow!(
                        "Permission denied by user for '{display_id}'."
                    )),
                )
            }
            Ok(InteractionOutcome::Permission(PermissionDecision::Deny)) => (
                "user denied",
                Err(anyhow::anyhow!(
                    "Permission denied by user for '{display_id}'."
                )),
            ),
            Err(InteractionStatus::Noninteractive) => (
                "prompt unavailable",
                Err(anyhow::anyhow!(crate::interaction::unavailable_permission(
                    "extension tool",
                    display_id,
                    crate::interaction::ApprovalRemedy::Risk(plan.tier()),
                ))),
            ),
            Err(_) => (
                "prompt cancelled",
                Err(anyhow::anyhow!(
                    "Permission request cancelled for '{display_id}'."
                )),
            ),
            Ok(_) => (
                "unexpected prompt response",
                Err(anyhow::anyhow!(
                    "Unexpected response to the extension tool permission request for '{display_id}'."
                )),
            ),
        };
        let decision = if result.is_ok() { "allow" } else { "deny" };
        self.authorization_ledger
            .record(plan, permission, level, decision, reason)
            .await?;
        result
    }
}

fn capability_effects(capabilities: &DeclaredCapabilities) -> Vec<ActionEffect> {
    if capabilities.capabilities.is_empty() {
        return vec![ActionEffect::ExternalWrite];
    }
    capabilities
        .capabilities
        .iter()
        .map(|capability| match capability {
            Capability::Read | Capability::UntrustedOutput => ActionEffect::Read,
            Capability::Write => ActionEffect::ExternalWrite,
            Capability::Network => ActionEffect::Network,
            Capability::Shell => ActionEffect::CodeExecution,
            Capability::Irreversible => ActionEffect::Irreversible,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Permission, PermissionMatchSource};

    fn permission_match(permission: Permission, source: PermissionMatchSource) -> PermissionMatch {
        PermissionMatch { permission, source }
    }

    #[tokio::test]
    async fn a_tool_nobody_can_approve_is_refused_for_good_with_the_level_that_allows_it() {
        let gate = ExtensionGate::new(
            PermissionManager::memory_only(),
            Arc::new(InteractionService::noninteractive()),
            YoloMode::with_level(ApprovalLevel::Ask),
            AuthorizationLedger::disabled(),
        );
        for (tier, advice) in [
            (RiskTier::Low, "--autonomy balanced."),
            (RiskTier::High, "--autonomy auto-accept."),
            (RiskTier::Destructive, "The user can approve it in the TUI."),
        ] {
            let plan = ActionPlan::new("mcp", "mcp.demo.run", [ActionEffect::Network])
                .with_risk_tier(tier);
            let (refusal, counted) =
                crate::interaction::refusal_without_approver(gate.resolve_permission(
                    "mcp.demo.run",
                    "mcp.demo.run",
                    PendingAuthorization {
                        plan: &plan,
                        permission: permission_match(
                            Permission::Ask,
                            PermissionMatchSource::Fallback,
                        ),
                        level: ApprovalLevel::Ask,
                    },
                    Err(InteractionStatus::Noninteractive),
                ))
                .await;
            assert!(counted, "{refusal}");
            assert!(refusal.contains(advice), "{refusal}");
            assert!(!refusal.contains("--autonomy yolo"), "{refusal}");
        }
    }

    #[test]
    fn deny_rule_wins() {
        assert_eq!(
            extension_gate(
                permission_match(Permission::Deny, PermissionMatchSource::HardDeny),
                RiskTier::Low,
                ApprovalLevel::Yolo,
            ),
            GateVerdict::Deny
        );
    }

    #[test]
    fn project_allow_rule_bypasses_the_active_level() {
        assert_eq!(
            extension_gate(
                permission_match(Permission::Allow, PermissionMatchSource::Project),
                RiskTier::High,
                ApprovalLevel::Ask,
            ),
            GateVerdict::AutoApproved {
                tier: RiskTier::High,
                matched_allow_rule: true,
            }
        );
    }

    #[test]
    fn undeclared_capabilities_need_a_prompt_at_balanced() {
        // High > Balanced's Medium ceiling.
        assert_eq!(
            extension_gate(
                permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                RiskTier::High,
                ApprovalLevel::Balanced,
            ),
            GateVerdict::NeedsPrompt
        );
    }

    #[test]
    fn declared_read_auto_approves_at_balanced_but_not_conservative() {
        assert_eq!(
            extension_gate(
                permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                RiskTier::Low,
                ApprovalLevel::Balanced,
            ),
            GateVerdict::AutoApproved {
                tier: RiskTier::Low,
                matched_allow_rule: false,
            }
        );
        assert_eq!(
            extension_gate(
                permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                RiskTier::Low,
                ApprovalLevel::Conservative,
            ),
            GateVerdict::NeedsPrompt
        );
    }

    #[test]
    fn conservative_never_auto_approves_above_read_only() {
        for tier in [RiskTier::Low, RiskTier::Medium, RiskTier::High] {
            assert_eq!(
                extension_gate(
                    permission_match(Permission::Ask, PermissionMatchSource::Fallback),
                    tier,
                    ApprovalLevel::Conservative,
                ),
                GateVerdict::NeedsPrompt,
                "{tier:?}"
            );
        }
    }
}
