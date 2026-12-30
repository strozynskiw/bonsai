//! Prompts runtime actions.

use super::*;
use crate::tui::event::{CoreAction, ModalAction, PendingConfirmation};

/// Map the shared prompt tiers onto [`PermissionDecision`] — the outcome type
/// of every prompt family except sandbox escalation. The session tier is the
/// permission service's `AllowMatching`.
pub(super) fn permission_decision(decision: PromptDecision) -> PermissionDecision {
    match decision {
        PromptDecision::AllowOnce => PermissionDecision::AllowOnce,
        PromptDecision::AllowSession => PermissionDecision::AllowMatching,
        PromptDecision::AllowSimilar => PermissionDecision::AllowSimilar,
        PromptDecision::AllowProject => PermissionDecision::AllowForProject,
        PromptDecision::DenyProject => PermissionDecision::DenyForProject,
        PromptDecision::AskSeparately => PermissionDecision::AskSeparately,
        PromptDecision::Deny => PermissionDecision::Deny,
    }
}

/// Map the shared prompt tiers onto [`EscalationDecision`]. Sandbox escapes
/// have no project tier (they are never persisted) — the keymap and the mouse
/// scrim never produce `AllowProject`/`DenyProject` for this family, so those
/// fall through to the fail-safe deny rather than silently widening (or
/// persisting) an approval.
pub(super) fn escalation_decision(decision: PromptDecision) -> EscalationDecision {
    match decision {
        PromptDecision::AllowOnce => EscalationDecision::AllowOnce,
        PromptDecision::AllowSession => EscalationDecision::AllowForSession,
        PromptDecision::AllowSimilar => EscalationDecision::AllowSimilar,
        PromptDecision::AllowProject
        | PromptDecision::DenyProject
        | PromptDecision::AskSeparately
        | PromptDecision::Deny => EscalationDecision::Deny,
    }
}

/// Answer whichever approval prompt is open: extract the request id and the
/// display string from the family's modal kind, close the modal, reset the
/// requesting tool's elapsed timer, and deliver the mapped decision through
/// the interaction service. Sandbox escalations route through
/// [`respond_to_sandbox_escalation`], which additionally emits the audit
/// banner (and deliberately skips the timer reset).
pub(super) fn respond_to_prompt_decision(
    app: &mut AppState,
    interaction: Arc<InteractionService>,
    family: PromptFamily,
    decision: PromptDecision,
) {
    if family == PromptFamily::SandboxEscalation {
        respond_to_sandbox_escalation(app, interaction, escalation_decision(decision));
        return;
    }
    let decision = permission_decision(decision);
    // Family-specific extractor: the matching modal kind yields the request id,
    // the string shown to the timer reset, and the log label. A mismatched
    // modal (stale action) is ignored, exactly like the per-family responders
    // this replaces.
    let (request_id, command, label) = match (family, app.modal.clone()) {
        (
            PromptFamily::Permission,
            Some(ModalKind::Detail(crate::tui::event::DetailModal::PermissionPrompt {
                request_id,
                command,
                ..
            })),
        ) => (request_id, command, "permission"),
        // For web domains the timer reset is best-effort for redirecting
        // WebFetch: time spent at this prompt must not count as network time.
        (
            PromptFamily::WebDomain,
            Some(ModalKind::Detail(crate::tui::event::DetailModal::WebDomainPrompt {
                request_id,
                url,
                ..
            })),
        ) => (request_id, url, "web domain"),
        (
            PromptFamily::ExtensionTool,
            Some(ModalKind::Detail(crate::tui::event::DetailModal::ExtensionToolPrompt {
                request_id,
                id,
                ..
            })),
        ) => (request_id, id, "extension tool"),
        (
            PromptFamily::HookTrust,
            Some(ModalKind::Detail(crate::tui::event::DetailModal::HookTrustPrompt {
                request_id,
                name,
                ..
            })),
        ) => (request_id, name, "hook trust"),
        _ => return,
    };

    app.dismiss_modal();
    app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
        command,
        at: std::time::Instant::now(),
    }));
    spawn_panicked(async move {
        if let Err(err) = interaction
            .respond(request_id, InteractionOutcome::Permission(decision))
            .await
        {
            tracing::warn!(error = ?err, "failed to deliver {label} decision");
        }
    });
}

pub(super) fn respond_to_sandbox_escalation(
    app: &mut AppState,
    interaction: Arc<InteractionService>,
    decision: EscalationDecision,
) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt {
        request_id,
        command,
        kind,
        ..
    })) = app.modal.clone()
    else {
        return;
    };

    if !kind.accepts(&decision) {
        return;
    }
    app.dismiss_modal();

    // Audit banner — reuse the existing status-notice mechanism so an approval is
    // durably recorded in the transcript (denials are not the audit subject).
    let scope = match decision {
        EscalationDecision::AllowOnce => Some("once"),
        EscalationDecision::AllowForSession => Some("for session"),
        EscalationDecision::AllowSimilar => Some("similar commands this session"),
        EscalationDecision::Deny => None,
    };
    if let Some(scope) = scope {
        let approval = match kind {
            crate::interaction::SandboxEscalationKind::Family {
                access: crate::interaction::SandboxAccess::Network,
                ..
            } if matches!(decision, EscalationDecision::AllowSimilar) => {
                "Network only, filesystem confined"
            }
            crate::interaction::SandboxEscalationKind::SandboxOnly
            | crate::interaction::SandboxEscalationKind::Family { .. } => "Sandbox escape",
            crate::interaction::SandboxEscalationKind::CommandAndSandbox
            | crate::interaction::SandboxEscalationKind::DestructiveCommandAndSandbox => {
                "Command and sandbox escape"
            }
        };
        push_command_message(
            app,
            CommandOutputKind::Status,
            &format!("⚠ {approval} approved ({scope}): {command}"),
        );
    }

    spawn_panicked(async move {
        if let Err(err) = interaction
            .respond(request_id, InteractionOutcome::SandboxEscalation(decision))
            .await
        {
            tracing::warn!(error = ?err, "failed to deliver sandbox escalation decision");
        }
    });
}

pub(super) fn respond_to_question_submit(app: &mut AppState, interaction: Arc<InteractionService>) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        request_id,
        cursor,
        selected,
        multiple,
        options,
        ..
    })) = app.modal.clone()
    else {
        return;
    };

    // The agent asked for a choice and has no use for an empty one, so Enter
    // with nothing ticked keeps the question open; Esc is how to dismiss it.
    // Clearing boxes that came ticked is an answer.
    let editing = app.modal_ui.question_mode.editing();
    if editing && !crate::interaction::valid_single_line_reply(&app.modal_ui.question_answer.1.text)
    {
        return;
    }
    if !editing
        && multiple
        && !selected.contains(&true)
        && !options.iter().any(|option| option.preselected)
    {
        return;
    }

    app.dismiss_modal();
    // Multi-select submits are faithful: an all-deselected submit delivers the
    // empty set instead of silently substituting the cursor row. Consumers
    // decide what empty means (/bug builds a minimal bundle).
    let answer = if options.is_empty() || editing {
        let (_, field) = std::mem::take(&mut app.modal_ui.question_answer);
        let text = field.text.trim().to_owned();
        if let crate::tui::event::QuestionMode::Note(choices) =
            std::mem::take(&mut app.modal_ui.question_mode)
        {
            InteractionAnswer::Annotated {
                choices,
                note: text,
            }
        } else {
            InteractionAnswer::Text(text)
        }
    } else if multiple {
        InteractionAnswer::Choices(
            selected
                .iter()
                .enumerate()
                .filter_map(|(idx, on)| on.then_some(idx))
                .collect(),
        )
    } else {
        InteractionAnswer::Choices(vec![cursor])
    };
    spawn_panicked(async move {
        if let Err(err) = interaction
            .respond(request_id, InteractionOutcome::Question(Some(answer)))
            .await
        {
            tracing::warn!(error = ?err, "failed to deliver question answer");
        }
    });
}

pub(super) fn respond_to_question_cancel(app: &mut AppState, interaction: Arc<InteractionService>) {
    let Some(ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
        request_id, ..
    })) = app.modal.clone()
    else {
        return;
    };

    app.dismiss_modal();
    spawn_panicked(async move {
        if let Err(err) = interaction
            .respond(request_id, InteractionOutcome::Question(None))
            .await
        {
            tracing::warn!(error = ?err, "failed to deliver question cancellation");
        }
    });
    app.reduce(AppAction::Core(CoreAction::CommandOutput {
        kind: CommandOutputKind::Status,
        text: "[question] Cancelled".to_string(),
    }));
}

pub(super) fn project_request(app: &AppState, family: PromptFamily) -> Option<u64> {
    use crate::tui::event::DetailModal::*;
    let modal = app.modal.as_ref()?;
    if PromptFamily::of_modal(modal)? != family {
        return None;
    }
    let ModalKind::Detail(detail) = modal else {
        return None;
    };
    match detail {
        PermissionPrompt {
            request_id, scope, ..
        } if scope.project() => Some(*request_id),
        WebDomainPrompt { request_id, .. }
        | ExtensionToolPrompt { request_id, .. }
        | HookTrustPrompt { request_id, .. } => Some(*request_id),
        _ => None,
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Modal(ModalAction::SubmitDenial(id)) => {
            let Some(PendingConfirmation::Denial {
                request,
                explanation,
            }) = &mut app.modal_ui.confirmation
            else {
                return ControlFlow::Break(());
            };
            if let Some((active, label)) = app.modal.as_ref().and_then(ModalKind::denial_target)
                && id == active
                && id == *request
                && crate::interaction::valid_single_line_reply(&explanation.text)
            {
                let outcome =
                    InteractionOutcome::DenyAndExplain(std::mem::take(&mut explanation.text));
                let command = label.map(str::to_owned);
                app.dismiss_modal();
                if let Some(command) = command {
                    app.reduce(AppAction::Modal(ModalAction::ResetPermissionToolTimer {
                        command,
                        at: std::time::Instant::now(),
                    }));
                }
                if let Err(err) = deps.interaction.respond(id, outcome).await {
                    tracing::warn!(error = ?err, "failed to deliver explained denial");
                }
            }
        }
        AppAction::Modal(ModalAction::PromptDecision { family, decision }) => {
            if matches!(
                app.modal_ui.confirmation,
                Some(PendingConfirmation::Denial { .. })
            ) {
                return ControlFlow::Break(());
            }
            if matches!(
                decision,
                PromptDecision::AllowProject | PromptDecision::DenyProject
            ) {
                if let Some(request) = project_request(app, family) {
                    app.modal_ui.confirmation =
                        Some(crate::tui::event::PendingConfirmation::Project {
                            family,
                            decision,
                            request,
                        });
                }
            } else {
                respond_to_prompt_decision(app, deps.interaction.clone(), family, decision);
            }
        }
        AppAction::Modal(ModalAction::QuestionSubmit) => {
            respond_to_question_submit(app, deps.interaction.clone());
        }
        AppAction::Modal(ModalAction::QuestionCancel) => {
            respond_to_question_cancel(app, deps.interaction.clone());
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
