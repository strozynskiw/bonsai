//! Onboarding runtime actions.

use super::*;
use crate::tui::event::{CoreAction, EffectAction, ModalAction};

pub(super) async fn skip_first_run(app: &mut AppState, storage: &Storage) {
    use crate::onboarding::{FirstRunCheckpoint, FirstRunStep};
    use crate::tui::event::WizardModal;

    if !matches!(
        app.modal,
        Some(ModalKind::Wizard(WizardModal::Onboarding {
            step: FirstRunStep::CredentialStorage,
            ..
        }))
    ) {
        return;
    }
    match storage
        .mark_first_run_checkpoint(FirstRunCheckpoint::Completed)
        .await
    {
        Ok(()) => {
            app.onboarding.first_run_step = None;
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
        }
        Err(error) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to skip first-run setup: {error:#}"),
        ),
    }
}

pub(super) async fn submit_first_run_step(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    use crate::onboarding::FirstRunStep;
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::Onboarding { step, cursor })) =
        app.modal.as_ref()
    else {
        return;
    };
    let step = *step;
    let cursor = *cursor;
    match step {
        FirstRunStep::CredentialStorage => save_credential_storage(app, &deps, cursor).await,
        FirstRunStep::Provider | FirstRunStep::Model if cursor < 2 => {
            let parent = app.modal.clone().map(Box::new);
            let connect = (step == FirstRunStep::Provider) == (cursor == 0);
            let providers = {
                let session = deps.session_store.lock().await;
                crate::commands::authorize_provider_choices(&deps.registry, &session)
            };
            if connect || !providers.iter().any(|entry| entry.authorized) {
                app.onboarding.first_run_step = Some(FirstRunStep::Provider);
                app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
                    crate::tui::event::PickerModal::AuthorizeProviderPicker {
                        providers,
                        query: String::new(),
                        cursor: 0,
                        offset: Default::default(),
                    },
                ))));
            } else {
                app.onboarding.first_run_step = Some(FirstRunStep::Model);
                crate::tui::run::open_cached_model_picker(
                    app,
                    deps.session_store.clone(),
                    deps.registry.clone(),
                    deps.model_catalog.clone(),
                )
                .await;
            }
            if matches!(app.modal, Some(ModalKind::Picker(_))) {
                app.modal_ui.picker_parent = parent;
            }
        }
        FirstRunStep::Provider => open_first_run_step(app, FirstRunStep::Model),
        FirstRunStep::Model => confirm_model_setup(app, &deps).await,
        FirstRunStep::WorkspaceTrust => confirm_workspace_trust(app, &deps, cursor).await,
        FirstRunStep::Sandbox => confirm_sandbox_setup(app, &deps, cursor).await,
        FirstRunStep::Autonomy => confirm_autonomy_setup(app, &deps, cursor).await,
        FirstRunStep::FirstPrompt => finish_first_run_setup(app),
    }
}

async fn save_credential_storage(app: &mut AppState, deps: &RuntimeActionDeps, cursor: usize) {
    let persistence = crate::session::CredentialPersistence::ALL
        .get(cursor)
        .copied()
        .unwrap_or_default();
    match deps.storage.begin_first_run(persistence).await {
        Ok(()) => {
            app.credential_persistence = persistence;
            if let Some(form) = app.auth_form_mut() {
                form.credential_persistence = persistence;
            }
            open_first_run_step(app, crate::onboarding::FirstRunStep::Provider);
        }
        Err(error) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save first-run credential setting: {error:#}"),
        ),
    }
}

async fn confirm_model_setup(app: &mut AppState, deps: &RuntimeActionDeps) {
    if let Err(error) = deps
        .storage
        .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::ModelConfirmed)
        .await
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save first-run model check: {error:#}"),
        );
        return;
    }
    open_first_run_step(app, crate::onboarding::FirstRunStep::WorkspaceTrust);
}

async fn confirm_workspace_trust(app: &mut AppState, deps: &RuntimeActionDeps, cursor: usize) {
    let project_id = match deps
        .storage
        .ensure_project(&deps.session_project_root)
        .await
    {
        Ok(project_id) => project_id,
        Err(error) => {
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Failed to resolve workspace trust: {error:#}"),
            );
            return;
        }
    };
    let gate =
        match crate::workspace_trust::WorkspaceTrustGate::load(deps.storage.clone(), project_id)
            .await
        {
            Ok(gate) => gate,
            Err(error) => {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Failed to load workspace trust: {error:#}"),
                );
                return;
            }
        };
    let state = if cursor == 0 {
        crate::workspace_trust::WorkspaceTrust::Trusted
    } else {
        crate::workspace_trust::WorkspaceTrust::Restricted
    };
    if let Err(error) = gate.set_state(state).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save workspace trust: {error:#}"),
        );
        return;
    }
    if state == crate::workspace_trust::WorkspaceTrust::Trusted {
        app.notices.project_reload_pending = true;
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Workspace trusted. Project-owned features activate on the next launch.",
        );
    }
    open_first_run_step(app, crate::onboarding::FirstRunStep::Sandbox);
}

async fn confirm_sandbox_setup(app: &mut AppState, deps: &RuntimeActionDeps, cursor: usize) {
    let Some(sandbox) = app.sandbox.as_ref().cloned() else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Sandbox detection is not ready; try again.",
        );
        return;
    };
    // Cursor order matches `sandbox_lines`: confined + network blocked
    // (recommended), confined + network allowed, unconfined.
    use crate::sandbox::NetworkMode;
    let (want_enabled, network) = match cursor {
        0 => (
            true,
            if sandbox.network_mode() == NetworkMode::Deny {
                NetworkMode::Deny
            } else {
                NetworkMode::Auto
            },
        ),
        1 => (true, NetworkMode::Allow),
        _ => (false, NetworkMode::Deny),
    };
    let sandbox_available = sandbox.backend().is_available();
    let enabled = want_enabled && sandbox_available;
    if want_enabled && !sandbox_available {
        push_command_message(
            app,
            CommandOutputKind::Status,
            &crate::commands::sandbox_unavailable_message(),
        );
    }
    if let Err(error) = persist_sandbox_review(&deps.storage, enabled, network).await {
        push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
        return;
    }
    sandbox.set_enabled(enabled);
    sandbox.set_network_mode(network);
    open_first_run_step(app, crate::onboarding::FirstRunStep::Autonomy);
}

async fn confirm_autonomy_setup(app: &mut AppState, deps: &RuntimeActionDeps, cursor: usize) {
    let level = crate::tool::ApprovalLevel::ALL
        .get(cursor)
        .copied()
        .unwrap_or_default();
    deps.yolo_mode.set_level(level);
    app.reduce(AppAction::Core(CoreAction::SetApprovalLevel(level)));
    if let Err(error) = deps.storage.set_approval_level(level).await {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save autonomy setting: {error:#}"),
        );
        return;
    }
    if let Err(error) = deps
        .storage
        .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::AutonomyReviewed)
        .await
    {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to save first-run autonomy check: {error:#}"),
        );
        return;
    }
    open_first_run_step(app, crate::onboarding::FirstRunStep::FirstPrompt);
}

fn finish_first_run_setup(app: &mut AppState) {
    app.onboarding.first_run_step = Some(crate::onboarding::FirstRunStep::FirstPrompt);
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
    let message = if app.active_provider_needs_authorization() {
        "Use /authorize to connect this provider or /model to choose a connected model. Then send your first prompt."
    } else {
        "Send your first prompt to finish setup. Onboarding completes after a successful run."
    };
    push_command_message(app, CommandOutputKind::Status, message);
}

async fn persist_sandbox_review(
    storage: &Storage,
    enabled: bool,
    network: crate::sandbox::NetworkMode,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    storage
        .set_sandbox_enabled(enabled)
        .await
        .context("Failed to save sandbox setting")?;
    storage
        .set_sandbox_network_mode(network)
        .await
        .context("Failed to save sandbox network setting")?;
    storage
        .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::SandboxReviewed)
        .await
        .context("Failed to save first-run sandbox check")?;
    Ok(())
}

pub(crate) fn open_first_run_step(app: &mut AppState, step: crate::onboarding::FirstRunStep) {
    app.onboarding.first_run_step = Some(step);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::Onboarding {
            step,
            cursor: step.default_choice(),
        },
    ))));
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Modal(ModalAction::OnboardingSubmit) => {
            submit_first_run_step(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::OnboardingSkip) => {
            skip_first_run(app, &deps.storage).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
