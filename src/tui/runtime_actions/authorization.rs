//! Authorization runtime actions.

use super::*;
use crate::tui::event::{CoreAction, ModalAction, PickerAction};

pub(super) async fn submit_api_key_prompt(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(request) = AuthorizationRequest::prepare(app, &deps) else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    tracing::info!(provider = %request.provider_id, "submitting provider authorization");
    let generation = app.command_generation();
    spawn_panicked(async move {
        let event = match request.execute(&deps).await {
            Ok(applied) => applied.event(generation),
            Err(error) => failed_action(generation, "Authorization failed", &error),
        };
        let _ = deps.runtime_sender.send(event);
    });
}

struct AuthorizationRequest {
    provider_id: String,
    input: AuthInput,
    persistence: crate::session::CredentialPersistence,
}

impl AuthorizationRequest {
    fn prepare(app: &mut AppState, deps: &RuntimeActionDeps) -> Option<Self> {
        let Some(ModalKind::Detail(crate::tui::event::DetailModal::ApiKeyPrompt {
            provider_id,
            ..
        })) = &app.modal
        else {
            return None;
        };
        let provider_id = provider_id.clone();
        if app.task_state.is_busy() {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Authorization cannot run while the agent is running.",
            );
            return None;
        }
        let Some(factory) = deps.registry.get(&provider_id) else {
            push_command_message(
                app,
                CommandOutputKind::Error,
                &format!("Unknown provider '{provider_id}'."),
            );
            return None;
        };
        let persistence = app.auth_form()?.credential_persistence;
        let input = authorization_input(app, factory.metadata().auth_requirement, persistence)?;
        Some(Self {
            provider_id,
            input,
            persistence,
        })
    }

    async fn execute(self, deps: &RuntimeActionDeps) -> anyhow::Result<AppliedAction> {
        // Canonical lock order: session_store before agent.
        let mut session = deps.session_store.lock().await;
        let mutation = authorize_provider_with_input_as_current(
            &deps.registry,
            &self.provider_id,
            self.input,
            &mut session,
            Some(&deps.model_catalog),
        )
        .await?;
        debug_assert_eq!(
            mutation.committed_state,
            crate::commands::ProviderAuthorizationState::Authorized
        );
        let requested_persistent_store = !matches!(
            self.persistence,
            crate::session::CredentialPersistence::Session
        );
        let mut messages = if requested_persistent_store
            && matches!(
                session.session(&self.provider_id).credential_source,
                crate::session::CredentialSource::Session
            ) {
            vec![CommandOutputEvent {
                kind: CommandOutputKind::Status,
                text: format!(
                    "{} unavailable; the API key is available only for this session.",
                    self.persistence.label()
                ),
            }]
        } else {
            Vec::new()
        };
        messages.extend(
            mutation
                .warnings
                .into_iter()
                .map(|warning| CommandOutputEvent {
                    kind: CommandOutputKind::Status,
                    text: warning.to_string(),
                }),
        );
        let provider = selection_for_session(&session);
        let mut agent = deps.agent.lock().await;
        crate::commands::rebuild_agent_provider(
            &mut agent,
            &deps.registry,
            &session,
            Some(&deps.model_catalog),
        );
        Ok(AppliedAction {
            provider,
            context_report: agent.context_report(),
            messages,
            open_modal: None,
        })
    }
}

fn authorization_input(
    app: &mut AppState,
    requirement: AuthRequirement,
    persistence: crate::session::CredentialPersistence,
) -> Option<AuthInput> {
    let form = app.auth_form()?;
    Some(match requirement {
        AuthRequirement::ApiKeyOptional | AuthRequirement::EndpointApiKey => {
            let base_url = form.provider_base_url_input.clone();
            if base_url.trim().is_empty() {
                return None;
            }
            let context_window = match form.parsed_context_window() {
                Ok(value) => value,
                Err(message) => {
                    push_command_message(app, CommandOutputKind::Error, &message);
                    return None;
                }
            };
            AuthInput::OpenAiCompatible {
                base_url,
                api_key: non_empty_trimmed(form.api_key_input.clone()),
                model: non_empty_trimmed(form.provider_model_input.clone()),
                context_window,
                credential_persistence: persistence,
            }
        }
        AuthRequirement::ApiKeyRequired => {
            let api_key = form.api_key_input.clone();
            if api_key.trim().is_empty() {
                return None;
            }
            AuthInput::ApiKey {
                api_key,
                persistence,
                base_url: form
                    .selected_origin()
                    .map(|origin| origin.base_url.to_string()),
            }
        }
        AuthRequirement::CodexCache => AuthInput::FromCodexCache,
    })
}

pub(super) fn submit_authorize_provider_picker(
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
        providers,
        query,
        cursor,
        ..
    })) = app.modal.clone()
    else {
        tracing::debug!("AuthorizeProviderPickerSubmit ignored: no picker modal");
        return;
    };
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Authorization cannot run while the agent is running.",
        );
        return;
    }
    // `cursor` indexes the filtered view, so resolve the selection the same way.
    let filtered = crate::tui::pickers::filter_authorize_providers(&providers, &query);
    let Some(provider) = filtered
        .get(cursor.min(filtered.len().saturating_sub(1)))
        .copied()
    else {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        return;
    };
    let selection = ProviderSelection {
        provider_id: provider.provider_id.clone(),
    };
    let input = format!("/authorize {}", selection.provider_id);
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    let command_deps = deps.command_task_deps(
        app.credential_persistence,
        app.persona.active_persona.builtin(),
    );
    if let Err(err) = tasks.start_command(
        input,
        app.transcript.to_vec(),
        app.command_generation(),
        command_deps,
    ) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
    }
}

pub(super) fn submit_unauthorize_provider_picker(app: &mut AppState) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::UnauthorizeProviderPicker {
        providers,
        query,
        cursor,
        ..
    })) = app.modal.clone()
    else {
        tracing::debug!("UnauthorizeProviderPickerSubmit ignored: no picker modal");
        return;
    };
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Unauthorize cannot run while the agent is running.",
        );
        return;
    }
    // `cursor` indexes the filtered view, so resolve the selection the same way.
    let filtered = crate::tui::pickers::filter_authorize_providers(&providers, &query);
    let Some(provider) = filtered
        .get(cursor.min(filtered.len().saturating_sub(1)))
        .copied()
    else {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Confirm(crate::tui::event::ConfirmModal::Unauthorize {
            provider_id: provider.provider_id.clone(),
            display_name: provider.provider_label.clone(),
        }),
    )));
}

pub(super) fn submit_unauthorize_confirm(
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::Unauthorize {
        provider_id, ..
    })) = app.modal.clone()
    else {
        tracing::debug!("UnauthorizeConfirmSubmit ignored: no confirm modal");
        return;
    };
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Unauthorize cannot run while the agent is running.",
        );
        return;
    }
    let input = format!("/unauthorize {provider_id}");
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    let command_deps = deps.command_task_deps(
        app.credential_persistence,
        app.persona.active_persona.builtin(),
    );
    if let Err(err) = tasks.start_command(
        input,
        app.transcript.to_vec(),
        app.command_generation(),
        command_deps,
    ) {
        app.reduce(AppAction::Core(CoreAction::Runtime(
            RuntimeEvent::TaskPanicked(err),
        )));
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let tasks = &mut *context.tasks;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::ApiKeyInputSubmit) => {
            submit_api_key_prompt(app, deps.clone()).await;
        }
        AppAction::Picker(PickerAction::AuthorizeProviderPickerSubmit) => {
            submit_authorize_provider_picker(app, tasks, deps.clone());
        }
        AppAction::Picker(PickerAction::UnauthorizeProviderPickerSubmit) => {
            submit_unauthorize_provider_picker(app);
        }
        AppAction::Picker(PickerAction::UnauthorizeConfirmSubmit) => {
            submit_unauthorize_confirm(app, tasks, deps.clone());
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
