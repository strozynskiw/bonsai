//! Onboarding runtime actions.

use super::*;
use crate::tui::event::{CoreAction, EffectAction, ModalAction};

pub(super) async fn skip_first_run(app: &mut AppState, storage: &Storage) {
    use crate::onboarding::{FirstRunCheckpoint, FirstRunStep};
    use crate::tui::event::WizardModal;

    if !matches!(
        app.modal,
        Some(ModalKind::Wizard(WizardModal::Onboarding {
            step: FirstRunStep::Provider,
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
    match (*step, *cursor) {
        (FirstRunStep::Provider, 0) => {
            let providers = {
                let session = deps.session_store.lock().await;
                crate::commands::authorize_provider_choices(&deps.registry, &session)
            };
            open_over_setup(
                app,
                crate::tui::event::PickerModal::AuthorizeProviderPicker {
                    providers,
                    query: String::new(),
                    cursor: 0,
                    offset: Default::default(),
                },
            );
        }
        (FirstRunStep::Provider, 1) => open_local_model_setup(app, &deps).await,
        (FirstRunStep::Provider, _) => {
            app.reduce(AppAction::Modal(ModalAction::CloseModal));
            app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
        }
        (FirstRunStep::Safety, 0) => {
            finish_setup(app, &deps, crate::workspace_trust::WorkspaceTrust::Trusted).await;
        }
        (FirstRunStep::Safety, 1) => {
            finish_setup(
                app,
                &deps,
                crate::workspace_trust::WorkspaceTrust::Restricted,
            )
            .await;
        }
        (FirstRunStep::Safety, _) => open_over_setup(
            app,
            crate::tui::event::PickerModal::ModePicker {
                rows: Vec::new(),
                cursor: 0,
            },
        ),
    }
}

/// Open a picker that returns to the setup screen when it is closed.
fn open_over_setup(app: &mut AppState, picker: crate::tui::event::PickerModal) {
    let parent = app.modal.clone().map(Box::new);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        picker,
    ))));
    app.modal_ui.picker_parent = parent;
}

async fn open_local_model_setup(app: &mut AppState, deps: &RuntimeActionDeps) {
    match crate::tui::run::local_model_wizard_state_for_input(
        "/wizard",
        &deps.model_catalog,
        deps.storage.home_dir(),
        app.credential_persistence,
    )
    .await
    {
        Ok(state) => app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
            crate::tui::event::WizardModal::LocalModelWizard {
                state: Box::new(state),
            },
        )))),
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}

/// Save the trust decision, the only choice setup cannot make for the user,
/// and return to the composer.
async fn finish_setup(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    trust: crate::workspace_trust::WorkspaceTrust,
) {
    if let Err(error) = save_setup(deps, trust).await {
        push_command_message(app, CommandOutputKind::Error, &format!("{error:#}"));
        return;
    }
    app.onboarding.first_run_step = None;
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));
    if trust == crate::workspace_trust::WorkspaceTrust::Trusted {
        app.notices.project_reload_pending = true;
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Workspace trusted. Project-owned features activate on the next launch.",
        );
    }
    if !app.onboarding.send_when_connected {
        push_command_message(
            app,
            CommandOutputKind::Status,
            "Ready. Describe a task to start.",
        );
    }
}

async fn save_setup(
    deps: &RuntimeActionDeps,
    trust: crate::workspace_trust::WorkspaceTrust,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let project_id = deps
        .storage
        .ensure_project(&deps.session_project_root)
        .await
        .context("Failed to resolve workspace trust")?;
    crate::workspace_trust::WorkspaceTrustGate::load(deps.storage.clone(), project_id)
        .await
        .context("Failed to load workspace trust")?
        .set_state(trust)
        .await
        .context("Failed to save workspace trust")?;
    deps.storage
        .mark_first_run_checkpoint(crate::onboarding::FirstRunCheckpoint::Completed)
        .await
        .context("Failed to finish first-run setup")
}

pub(crate) fn open_first_run_step(app: &mut AppState, step: crate::onboarding::FirstRunStep) {
    app.onboarding.first_run_step = Some(step);
    // An earlier decision to keep the project restricted stays selected.
    let restricted =
        step == crate::onboarding::FirstRunStep::Safety && app.onboarding.workspace_restricted;
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::Onboarding {
            step,
            cursor: usize::from(restricted),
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
        AppAction::Modal(ModalAction::OnboardingSubmit) if app.onboarding.typing => {
            app.onboarding.typing = false;
        }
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
