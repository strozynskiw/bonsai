//! Local models runtime actions.

use super::*;
use crate::tui::event::ModalEvent;
use crate::tui::event::{CoreAction, ModalAction, PickerAction};

pub(super) fn submit_local_model_wizard(app: &mut AppState, deps: Arc<RuntimeActionDeps>) -> bool {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state })) =
        app.modal.as_ref()
    else {
        return true;
    };
    if state.loading {
        return true;
    }
    match state.step {
        LocalModelWizardStep::Setup => {
            let request_id = app.next_local_model_wizard_request_id();
            if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard {
                state,
            })) = &mut app.modal
            {
                start_local_model_fetch(state, request_id, deps.runtime_sender.clone());
            }
            true
        }
        LocalModelWizardStep::Review => {
            start_local_model_commit(app, deps);
            true
        }
        LocalModelWizardStep::SelectModels | LocalModelWizardStep::Metadata => false,
    }
}

pub(super) fn start_local_model_fetch(
    state: &mut LocalModelWizardState,
    request_id: u64,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
) {
    if let Err(message) = state.validate_setup() {
        state.error = Some(message);
        return;
    }
    state.mark_fetch_started(request_id);
    let request = state.clone();
    spawn_panicked(async move {
        let result = crate::tui::local_model_wizard::fetch_wizard_models(&request)
            .await
            .map_err(|err| {
                crate::tui::event::UiError::new("Model fetch failed", format!("{err:#}"))
            });
        let _ = sender.send(RuntimeEvent::Modal(ModalEvent::WizardFetchFinished {
            request_id,
            result,
        }));
    });
}

pub(super) fn start_local_model_commit(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(request) = LocalModelCommit::prepare(app, &deps) else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Command,
    )));
    let generation = app.command_generation();
    spawn_panicked(async move {
        let event = match request.execute(&deps).await {
            Ok(applied) => applied.event(generation),
            Err(error) => failed_action(generation, "Local model setup failed", &error),
        };
        let _ = deps.runtime_sender.send(event);
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatalogWriteMode {
    Create,
    Replace,
}

struct LocalCredentials {
    api_key: String,
    source: crate::session::CredentialSource,
}

impl LocalCredentials {
    async fn apply(
        self,
        session: &mut SessionStore,
        provider_id: &str,
        mode: CatalogWriteMode,
    ) -> Option<CommandOutputEvent> {
        if mode == CatalogWriteMode::Replace && self.api_key.is_empty() {
            return None;
        }
        let requested_keyring = matches!(self.source, crate::session::CredentialSource::Keyring);
        let resolved_source = session
            .set_provider_credential(provider_id, self.api_key, self.source)
            .await;
        (requested_keyring && matches!(resolved_source, crate::session::CredentialSource::Session)).then(|| CommandOutputEvent {
            kind: CommandOutputKind::Status,
            text: "OS credential store unavailable; the API key is available only for this session.".to_string(),
        })
    }
}

struct LocalModelCommit {
    input: crate::model_catalog::LocalCatalogEntryInput,
    credentials: LocalCredentials,
    mode: CatalogWriteMode,
    provider_id: String,
    home_dir: std::path::PathBuf,
    trusted_project_root: Option<std::path::PathBuf>,
}

impl LocalModelCommit {
    fn prepare(app: &mut AppState, deps: &RuntimeActionDeps) -> Option<Self> {
        if app.task_state.is_busy() {
            push_command_message(
                app,
                CommandOutputKind::Error,
                "Local model wizard cannot commit while the agent is running.",
            );
            return None;
        }
        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::LocalModelWizard { state })) =
            &mut app.modal
        else {
            return None;
        };
        let input = match state.catalog_input() {
            Ok(input) => input,
            Err(message) => {
                state.error = Some(message);
                return None;
            }
        };
        let credentials = LocalCredentials {
            api_key: non_empty_trimmed(state.api_key.clone()).unwrap_or_default(),
            source: state.credential_persistence.source(),
        };
        let mode = if state.editing_existing {
            CatalogWriteMode::Replace
        } else {
            CatalogWriteMode::Create
        };
        state.mark_commit_started();
        Some(Self {
            provider_id: input.connection.id.to_string(),
            input,
            credentials,
            mode,
            home_dir: deps.storage.home_dir().to_path_buf(),
            trusted_project_root: deps
                .model_catalog
                .trusted_project_root()
                .map(Path::to_path_buf),
        })
    }

    async fn execute(self, deps: &RuntimeActionDeps) -> anyhow::Result<CatalogAction> {
        let report = match self.mode {
            CatalogWriteMode::Create => {
                crate::model_catalog::write_local_catalog_entry(&self.home_dir, self.input)?
            }
            CatalogWriteMode::Replace => {
                crate::model_catalog::replace_local_catalog_entry(&self.home_dir, self.input)?
            }
        };
        let resources =
            CatalogResources::load(&self.home_dir, self.trusted_project_root.as_deref())?;
        let default_model = report
            .model_ids
            .first()
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("local catalog writer returned no models"))?;
        let mut messages = vec![local_catalog_notice(
            self.mode,
            &self.provider_id,
            report.model_ids.len(),
        )];
        // Canonical lock order: session_store before agent.
        let mut session = deps.session_store.lock().await;
        session.ensure_provider(&self.provider_id);
        crate::tui::local_model_wizard::apply_written_provider(
            &mut session,
            &self.provider_id,
            &report.connection_id,
            self.mode == CatalogWriteMode::Replace,
            &resources
                .model_catalog
                .targets_for_connection(&report.connection_id),
            &default_model,
        );
        if let Some(warning) = self
            .credentials
            .apply(&mut session, &self.provider_id, self.mode)
            .await
        {
            messages.push(warning);
        }
        initialize_local_provider(
            &mut session,
            &self.provider_id,
            &report.connection_id,
            &resources.model_catalog,
        );
        session.save_async().await?;
        let provider = selection_for_session(&session);
        let mut agent = deps.agent.lock().await;
        crate::commands::rebuild_agent_provider(
            &mut agent,
            &resources.registry,
            &session,
            Some(&resources.model_catalog),
        );
        Ok(CatalogAction {
            resources,
            applied: AppliedAction {
                provider,
                context_report: agent.context_report(),
                messages,
                open_modal: None,
            },
        })
    }
}

fn initialize_local_provider(
    session: &mut SessionStore,
    provider_id: &str,
    connection_id: &ConnectionId,
    catalog: &ModelCatalog,
) {
    let provider = session.session_mut(provider_id);
    provider.set_base_url(
        catalog
            .connection(connection_id)
            .map(|connection| connection.default_base_url.to_string())
            .unwrap_or_default(),
    );
    provider.account_id.clear();
    provider.is_fedramp_account = false;
    provider.authorized_at = Some(std::time::SystemTime::now());
}

fn local_catalog_notice(
    mode: CatalogWriteMode,
    provider_id: &str,
    model_count: usize,
) -> CommandOutputEvent {
    CommandOutputEvent {
        kind: CommandOutputKind::Status,
        text: format!(
            "{} provider `{provider_id}` with {model_count} model{}.",
            if mode == CatalogWriteMode::Replace {
                "Updated"
            } else {
                "Added"
            },
            if model_count == 1 { "" } else { "s" }
        ),
    }
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::LocalModelWizard(
            crate::tui::event::LocalModelWizardAction::Submit,
        )) => {
            if !submit_local_model_wizard(app, deps.clone()) {
                return ControlFlow::Continue(AppAction::Picker(PickerAction::LocalModelWizard(
                    crate::tui::event::LocalModelWizardAction::Submit,
                )));
            }
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
