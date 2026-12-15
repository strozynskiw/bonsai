//! Provider-manager runtime actions.

use crate::tui::event::{CoreAction, EffectAction, ModalAction, PickerAction};

use super::*;

mod mutation;

// ── /providers manager ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
enum ProviderMutation {
    /// Delete a custom provider's catalog files, credentials, and live cache.
    Remove(crate::model_catalog::ConnectionId),
    /// Hide a built-in behind an `enabled = false` user patch (credentials kept).
    Disable(crate::model_catalog::ConnectionId),
    /// Delete the disable patch written by `Disable`.
    Enable(crate::model_catalog::ConnectionId),
}

impl ProviderMutation {
    fn connection_id(&self) -> &crate::model_catalog::ConnectionId {
        match self {
            Self::Remove(id) | Self::Disable(id) | Self::Enable(id) => id,
        }
    }
}

/// Open the `/providers` manager modal with freshly built rows.
pub(super) async fn open_provider_manager(app: &mut AppState, deps: &RuntimeActionDeps) {
    let rows = {
        let session = deps.session_store.lock().await;
        crate::tui::provider_manager::provider_manager_rows(
            &deps.registry,
            &session,
            &deps.model_catalog,
        )
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
            offset: Default::default(),
            rows,
            filter: String::new(),
            searching: false,
            cursor: 0,
        }),
    )));
}

fn selected_provider_row(
    app: &AppState,
) -> Option<crate::tui::provider_manager::ProviderManagerRow> {
    let Some(ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
        rows,
        filter,
        cursor,
        ..
    })) = app.modal.as_ref()
    else {
        return None;
    };
    // `cursor` indexes the filtered view; map it back to the underlying row.
    crate::tui::provider_manager::provider_manager_filtered(rows, filter)
        .get(*cursor)
        .copied()
        .cloned()
}

pub(super) fn open_provider_manager_edit(app: &mut AppState, deps: &RuntimeActionDeps) {
    use crate::tui::provider_manager::ProviderOrigin;
    let Some(row) = selected_provider_row(app) else {
        return;
    };
    match row.origin {
        ProviderOrigin::Custom => {}
        // Non-editable providers open the read-only detail view — which carries
        // the /authorize + disable guidance — instead of pushing an identical
        // status line to the transcript on every keypress.
        ProviderOrigin::Project | ProviderOrigin::BuiltIn => {
            open_provider_detail(app, deps);
            return;
        }
    }
    match crate::tui::local_model_wizard::wizard_state_for_provider_id(
        &row.connection_id,
        &deps.model_catalog,
        deps.storage.home_dir(),
        app.credential_persistence,
    ) {
        Ok(state) => app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
            crate::tui::event::WizardModal::LocalModelWizard {
                state: Box::new(state),
            },
        )))),
        Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
    }
}

/// Open the read-only detail view for the selected provider, resolving its
/// metadata (env vars, endpoint, transport) and available models. The manager's
/// list and cursor ride along so Esc restores it losslessly.
pub(super) fn open_provider_detail(app: &mut AppState, deps: &RuntimeActionDeps) {
    let (row, cursor, return_rows, return_filter) = {
        let Some(ModalKind::Manager(crate::tui::event::ManagerModal::ProviderManager {
            rows,
            filter,
            cursor,
            ..
        })) = app.modal.as_ref()
        else {
            return;
        };
        // `cursor` indexes the filtered view; resolve the underlying row there.
        let Some(row) = crate::tui::provider_manager::provider_manager_filtered(rows, filter)
            .get(*cursor)
            .copied()
            .cloned()
        else {
            return;
        };
        (row, *cursor, rows.clone(), filter.clone())
    };

    let metadata = deps
        .registry
        .lookup(&row.connection_id)
        .map(|factory| factory.metadata());
    let models = row
        .connection_id
        .parse::<crate::model_catalog::ConnectionId>()
        .map(|connection_id| {
            let fallback = metadata
                .map(|metadata| metadata.seed_model_list())
                .unwrap_or_default();
            deps.model_catalog
                .available_models_for_connection(&connection_id, fallback)
        })
        .unwrap_or_default();

    let detail = crate::tui::provider_manager::build_provider_detail(
        &row,
        metadata,
        models,
        return_rows,
        cursor,
        return_filter,
    );
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Manager(crate::tui::event::ManagerModal::ProviderDetail {
            detail: Box::new(detail),
        }),
    )));
    app.modal_ui.modal_scroll = 0;
}

pub(super) fn provider_manager_remove_selected(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    use crate::tui::provider_manager::ProviderOrigin;
    let Some(row) = selected_provider_row(app) else {
        return;
    };
    let Ok(connection_id) = row
        .connection_id
        .parse::<crate::model_catalog::ConnectionId>()
    else {
        return;
    };
    match row.origin {
        ProviderOrigin::Custom => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove {
                    connection_id: row.connection_id,
                    display_name: row.display_name,
                    disable_builtin: false,
                }),
            )));
        }
        ProviderOrigin::Project => push_command_message(
            app,
            CommandOutputKind::Status,
            "Project providers are managed by trusted `.bonsai/providers` and `.bonsai/models` files.",
        ),
        ProviderOrigin::BuiltIn if row.enabled => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove {
                    connection_id: row.connection_id,
                    display_name: row.display_name,
                    disable_builtin: true,
                }),
            )));
        }
        // Re-enabling a disabled built-in needs no confirmation.
        ProviderOrigin::BuiltIn => {
            start_provider_mutation(app, deps, ProviderMutation::Enable(connection_id));
        }
    }
}

pub(super) fn submit_provider_remove_confirm(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove {
        connection_id,
        disable_builtin,
        ..
    })) = app.modal.as_ref()
    else {
        return;
    };
    let Ok(connection_id) = connection_id.parse::<crate::model_catalog::ConnectionId>() else {
        return;
    };
    let mutation = if *disable_builtin {
        ProviderMutation::Disable(connection_id)
    } else {
        ProviderMutation::Remove(connection_id)
    };
    start_provider_mutation(app, deps, mutation);
}

/// Handle a `/providers [subcommand]` invocation from the idle Submit arm.
pub(in crate::tui) async fn handle_providers_command(
    args: &str,
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let mut parts = args.split_whitespace();
    let subcommand = parts.next().unwrap_or("");
    let id_arg = parts.next().unwrap_or("");
    match (subcommand, id_arg) {
        ("" | "list", _) => open_provider_manager(app, &deps).await,
        ("add", _) => {
            let mut state = LocalModelWizardState::with_persistence(app.credential_persistence);
            // A running local server is the common case; probe for it first so
            // the wizard opens on the model list instead of a blank URL form.
            let connections = deps.model_catalog.connections();
            let taken_ids: Vec<String> = connections
                .iter()
                .map(|connection| connection.id.to_string())
                .collect();
            let known_base_urls: Vec<String> = connections
                .iter()
                .map(|connection| connection.default_base_url.to_string())
                .collect();
            state.taken_ids = taken_ids.clone();
            // Probing a dead endpoint is a refused connection, not a hang: the
            // budget bounds anything slower than a local round trip.
            if let Some(found) =
                crate::tui::local_model_wizard::discover_local_endpoint(known_base_urls).await
            {
                state.apply_discovered_endpoint(found, &taken_ids);
            }
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
                crate::tui::event::WizardModal::LocalModelWizard {
                    state: Box::new(state),
                },
            ))));
        }
        ("edit", id) if !id.is_empty() => {
            match crate::tui::local_model_wizard::wizard_state_for_provider_id(
                id,
                &deps.model_catalog,
                deps.storage.home_dir(),
                app.credential_persistence,
            ) {
                Ok(state) => {
                    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
                        crate::tui::event::WizardModal::LocalModelWizard {
                            state: Box::new(state),
                        },
                    ))));
                }
                Err(message) => push_command_message(app, CommandOutputKind::Error, &message),
            }
        }
        ("remove" | "disable" | "enable", id) if !id.is_empty() => {
            open_provider_mutation_for_args(subcommand, id, app, deps);
        }
        _ => {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Usage: /providers [list|add|edit <id>|remove <id>|disable <id>|enable <id>]",
            );
        }
    }
}

/// Route `/providers remove|disable|enable <id>` to the right confirm modal or
/// mutation, enforcing custom-vs-built-in semantics.
pub(super) fn open_provider_mutation_for_args(
    subcommand: &str,
    id: &str,
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let Ok(connection_id) = id.parse::<crate::model_catalog::ConnectionId>() else {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Invalid provider id `{id}`."),
        );
        return;
    };
    let is_builtin = provider_is_builtin(&connection_id);
    let source = deps.model_catalog.connection_source(&connection_id);
    let is_project = source == crate::model_catalog::SourceKind::Project;
    let is_custom = !is_builtin && source == crate::model_catalog::SourceKind::User;
    let display_name = deps
        .model_catalog
        .connection(&connection_id)
        .map(|connection| connection.display_name.to_string())
        .or_else(|| {
            builtin_provider_connection(&connection_id)
                .map(|connection| connection.display_name.to_string())
        })
        .unwrap_or_else(|| id.to_string());
    match subcommand {
        "remove" | "disable" | "enable" if is_project => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!(
                "`{id}` is managed by trusted project catalog files; edit `.bonsai/providers` or `.bonsai/models` instead."
            ),
        ),
        "remove" if is_custom => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove {
                    connection_id: id.to_string(),
                    display_name,
                    disable_builtin: false,
                }),
            )));
        }
        "remove" => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("`{id}` is not a custom provider; built-ins can only be disabled."),
        ),
        "disable" if !is_custom => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Confirm(crate::tui::event::ConfirmModal::ProviderRemove {
                    connection_id: id.to_string(),
                    display_name,
                    disable_builtin: true,
                }),
            )));
        }
        "disable" => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("`{id}` is a custom provider; remove it instead of disabling."),
        ),
        "enable" => start_provider_mutation(app, deps, ProviderMutation::Enable(connection_id)),
        _ => {}
    }
}

pub(super) fn provider_is_builtin(connection_id: &crate::model_catalog::ConnectionId) -> bool {
    builtin_provider_connection(connection_id).is_some()
}

fn builtin_provider_connection(
    connection_id: &crate::model_catalog::ConnectionId,
) -> Option<crate::model_catalog::ConnectionSpec> {
    crate::model_catalog::ModelCatalog::load_builtin()
        .ok()
        .and_then(|catalog| catalog.connection(connection_id).cloned())
}

/// Apply a provider mutation off-thread, then reload the catalog/registry and
/// rebuild the agent provider — mirroring `start_local_model_commit`. The
/// manager modal reopens with fresh rows via the outcome's `open_modal`.
fn start_provider_mutation(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    mutation: ProviderMutation,
) {
    if app.task_state.is_busy() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Provider changes cannot run while the agent is running.",
        );
        return;
    }
    let request = mutation::ProviderMutationJob::new(&deps, mutation);
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    let generation = app.command_generation();
    spawn_panicked(async move {
        let event = match request.execute(&deps).await {
            Ok(applied) => applied.event(generation),
            Err(error) => failed_action(generation, "Provider change failed", &error),
        };
        let _ = deps.runtime_sender.send(event);
    });
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::ProviderManager(
            crate::tui::event::ProviderManagerAction::Add,
        )) => {
            app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
                crate::tui::event::WizardModal::LocalModelWizard {
                    state: Box::default(),
                },
            ))));
        }
        AppAction::Picker(PickerAction::ProviderManager(
            crate::tui::event::ProviderManagerAction::Edit,
        )) => {
            open_provider_manager_edit(app, deps.as_ref());
        }
        AppAction::Picker(PickerAction::ProviderManager(
            crate::tui::event::ProviderManagerAction::ShowDetail,
        )) => {
            open_provider_detail(app, deps.as_ref());
        }
        AppAction::Picker(PickerAction::ProviderManager(
            crate::tui::event::ProviderManagerAction::Remove,
        )) => {
            provider_manager_remove_selected(app, deps.clone());
        }
        AppAction::Effect(EffectAction::ProviderRemoveConfirmSubmit) => {
            submit_provider_remove_confirm(app, deps.clone());
        }
        AppAction::Effect(EffectAction::ProviderRemoveConfirmCancel) => {
            open_provider_manager(app, deps.as_ref()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
