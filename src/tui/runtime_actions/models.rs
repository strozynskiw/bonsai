//! Models runtime actions.

use super::*;
use crate::tui::event::ModalEvent;
use crate::tui::event::{CoreAction, EffectAction, ModalAction, PickerAction};

use super::execution::queue_deferred_model_selection;

/// Open the model picker to override the selected `/subagents` agent's
/// provider/model/effort. The chosen agent name is stashed so picker submit
/// writes an override rather than switching the session model.
pub(super) async fn override_selected_subtask_model(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some(agent) = app.selected_subtask().map(|sub| sub.agent.clone()) else {
        return;
    };
    let entries = {
        let session = deps.session_store.lock().await;
        app.sync_cached_model_choices(&session, &deps.registry, Some(&deps.model_catalog));
        app.choices.cached_model_choices.clone()
    };
    if entries.is_empty() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Authorize a provider before overriding a subagent model. Try `/authorize <provider>`.",
        );
        return;
    }
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ModelPicker {
            entries,
            state: crate::tui::app::ModelPickerState {
                target: crate::tui::app::ModelPickerTarget::Subagent(agent.to_string()),
                ..Default::default()
            },
        },
    ))));
}

pub(super) async fn submit_model_picker(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    use crate::tui::app::ModelPickerTarget;
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
        entries,
        state: picker,
    })) = &mut app.modal
    else {
        return;
    };
    if picker.target.is_composer() {
        let selection = composer_selection(picker, entries);
        let Some(selection) = selection else { return };
        let target = std::mem::take(&mut picker.target);
        submit_composer_model_picker(app, target, selection);
        return;
    }
    let Some(entry) = picker.selected_model(entries).cloned() else {
        return;
    };
    let reasoning = picker.selected_reasoning(&entry);
    // The picker shows what is wrong with a typed size, so it stays open.
    let Ok(size) = picker.size_change(&entry) else {
        return;
    };
    match &picker.target {
        ModelPickerTarget::SelfReview => set_review_model(app, &deps, &entry, reasoning).await,
        ModelPickerTarget::Subagent(agent) => {
            let agent = agent.clone();
            override_agent_model(app, agent, entry, reasoning);
        }
        ModelPickerTarget::Session => select_session_model(app, &deps, entry, reasoning, size),
        ModelPickerTarget::ComposerPrimary(_) | ModelPickerTarget::ComposerBackup(_) => {}
    }
}

async fn set_review_model(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    entry: &ModelOption,
    reasoning: crate::provider::ReasoningSelection,
) {
    let primary_effort = crate::model_catalog::parse_reasoning_effort(reasoning.as_str())
        .ok()
        .map(|_| reasoning.as_str().to_string());
    let settings = crate::subagent::BuiltinSubagentSettings {
        enabled: true,
        primary_model: Some(
            entry
                .selection_input()
                .unwrap_or_else(|| entry.model.clone()),
        ),
        primary_effort,
        fallback_model: None,
        fallback_effort: None,
    };
    match deps
        .storage
        .upsert_builtin_subagent_settings(crate::subagent::BuiltinSubagentId::SelfReview, &settings)
        .await
    {
        Ok(()) => {
            app.resources
                .builtin_subagents
                .upsert(crate::subagent::BuiltinSubagentId::SelfReview, settings);
            push_command_message(
                app,
                CommandOutputKind::Status,
                &format!("Self-review model set to {}.", entry.model),
            );
        }
        Err(err) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to set self-review model: {err:#}"),
        ),
    }
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
}

fn override_agent_model(
    app: &mut AppState,
    agent: String,
    entry: ModelOption,
    reasoning: crate::provider::ReasoningSelection,
) {
    let connection_id = entry.connection_id.parse().ok();
    let model_id = entry
        .model_id
        .as_deref()
        .and_then(|model| model.parse().ok());
    app.resources
        .subagent_model_overrides
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(
            agent,
            crate::subagent::SubagentModelOverride::explicit(
                entry.provider_id,
                connection_id,
                model_id,
                entry.model,
                reasoning,
            ),
        );
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    app.reduce(AppAction::Modal(ModalAction::OpenSubtaskList));
}

fn select_session_model(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    entry: ModelOption,
    reasoning: crate::provider::ReasoningSelection,
    size: crate::context_size::SizeChange,
) {
    let selection_input = entry.selection_input();
    let selection_label = selection_input
        .clone()
        .unwrap_or_else(|| entry.model.clone());
    let selection = ModelSelection {
        provider_id: entry.provider_id,
        connection_id: entry.connection_id,
        model_id: entry.model_id,
        model: entry.model,
        selection_input,
        reasoning,
        size,
    };
    if app.task_state.is_busy() {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        queue_deferred_model_selection(app, format!("/model {selection_label}"), selection);
        return;
    }
    app.reduce(AppAction::Modal(ModalAction::CloseModal));
    switch_model_selection(
        selection,
        app,
        deps.agent.clone(),
        deps.session_store.clone(),
        deps.registry.clone(),
        deps.model_catalog.clone(),
        deps.runtime_sender.clone(),
    );
}

/// `/refresh` — open the live refresh-status modal and spawn the async driver.
///
/// The driver refreshes models.dev and every authorized provider concurrently
/// (`FuturesUnordered`) and emits one [`ModalEvent::RefreshSourceCompleted`]
/// per source as it settles, so the modal updates live. A final
/// [`ModalEvent::RefreshAllSourcesCompleted`] marks the refresh as finished.
pub(super) async fn start_refresh(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let request = RefreshRequest::capture(&deps).await;
    let sources = request.pending_rows();
    if sources.is_empty() {
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: crate::tui::event::CommandOutputKind::Error,
            text: "No authorized providers to refresh. Try `/authorize <provider>`.".to_string(),
        }));
        return;
    }

    let generation = app.next_local_model_wizard_request_id();
    app.open_modal(
        ModalKind::Detail(crate::tui::event::DetailModal::Refresh {
            sources,
            cursor: 0,
            generation,
        }),
        crate::tui::app::ModalReturn::Caller,
    );

    spawn_panicked(request.run(
        deps.model_catalog.clone(),
        deps.runtime_sender.clone(),
        generation,
    ));
}

struct RefreshProvider {
    factory: Arc<dyn crate::provider::ProviderFactory>,
    session: crate::session::ProviderSession,
    display_name: String,
}

struct RefreshRequest {
    providers: Vec<RefreshProvider>,
    include_models_dev: bool,
}

impl RefreshRequest {
    async fn capture(deps: &RuntimeActionDeps) -> Self {
        let include_models_dev = deps.model_catalog.has_catalog_home_dir();
        let store = deps.session_store.lock().await;
        let providers = deps
            .registry
            .all()
            .iter()
            .filter_map(|factory| {
                let metadata = factory.metadata();
                let session = store.providers.get(metadata.id.as_ref())?;
                factory.is_authorized(session).then(|| RefreshProvider {
                    factory: factory.clone(),
                    session: session.clone(),
                    display_name: metadata.display_name.to_string(),
                })
            })
            .collect();
        Self {
            providers,
            include_models_dev,
        }
    }

    fn pending_rows(&self) -> Vec<crate::commands::RefreshSourceState> {
        use crate::commands::RefreshSourceState;
        let mut rows = Vec::new();
        if self.include_models_dev {
            rows.push(RefreshSourceState::pending("Models.dev"));
        }
        rows.extend(
            self.providers
                .iter()
                .map(|provider| RefreshSourceState::pending(provider.display_name.clone())),
        );
        rows
    }

    async fn run(
        self,
        catalog: Arc<ModelCatalog>,
        sender: mpsc::UnboundedSender<RuntimeEvent>,
        generation: u64,
    ) {
        use crate::commands::RefreshSourceState;
        use futures::{
            future::BoxFuture,
            stream::{FuturesUnordered, StreamExt},
        };
        let mut futures =
            FuturesUnordered::<BoxFuture<'static, (usize, RefreshSourceState)>>::new();
        if self.include_models_dev {
            let catalog = catalog.clone();
            futures.push(Box::pin(async move {
                (
                    0,
                    crate::commands::providers::refresh_models_dev_source(&catalog).await,
                )
            }));
        }
        let provider_base = futures.len();
        for (index, provider) in self.providers.into_iter().enumerate() {
            let catalog = catalog.clone();
            futures.push(Box::pin(async move {
                let source = crate::commands::providers::refresh_provider_source(
                    &provider.factory,
                    &provider.session,
                    &provider.display_name,
                    &catalog,
                )
                .await;
                (provider_base + index, source)
            }));
        }
        while let Some((index, source)) = futures.next().await {
            let _ = sender.send(RuntimeEvent::Modal(ModalEvent::RefreshSourceCompleted {
                generation,
                index,
                source,
            }));
        }
        let _ = sender.send(RuntimeEvent::Modal(
            ModalEvent::RefreshAllSourcesCompleted { generation },
        ));
    }
}

pub(super) enum ComposerSelection {
    Reset,
    Model(String, crate::provider::ReasoningSelection),
}

pub(super) fn composer_selection(
    picker: &crate::tui::app::ModelPickerState,
    entries: &[ModelOption],
) -> Option<ComposerSelection> {
    if picker.reset_selected() {
        return Some(ComposerSelection::Reset);
    }
    let entry = picker.selected_model(entries)?;
    Some(ComposerSelection::Model(
        format!("{}:{}", entry.connection_id, entry.display_model()),
        picker.selected_reasoning(entry),
    ))
}

pub(super) fn submit_composer_model_picker(
    app: &mut AppState,
    target: crate::tui::app::ModelPickerTarget,
    selection: ComposerSelection,
) {
    use crate::tui::app::ModelPickerTarget;
    let (mut state, field) = match target {
        ModelPickerTarget::ComposerPrimary(state) => (state, AgentComposerField::Model),
        ModelPickerTarget::ComposerBackup(state) => (state, AgentComposerField::BackupModel),
        ModelPickerTarget::Session
        | ModelPickerTarget::SelfReview
        | ModelPickerTarget::Subagent(_) => return,
    };
    match selection {
        ComposerSelection::Reset if field == AgentComposerField::Model => state.set_model(None),
        ComposerSelection::Reset => state.set_fallback_model(None),
        ComposerSelection::Model(selector, reasoning) => {
            state.field = field;
            state.set_focused_model_selection(selector, reasoning);
        }
    }
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::AgentComposer { state },
    ))));
}

pub(super) async fn assign_model_picker_shortcut(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
    key: ModelShortcutKey,
) {
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
        entries,
        state: picker,
    })) = app.modal.clone()
    else {
        tracing::debug!("ModelPickerAssignShortcut ignored: no picker modal");
        return;
    };
    let Some(entry) = picker.selected_model(&entries).cloned() else {
        tracing::debug!("ModelPickerAssignShortcut: no entry selected");
        return;
    };
    let reasoning = picker.selected_reasoning(&entry);
    let binding = ModelShortcutBinding {
        provider_id: entry
            .provider_id
            .parse()
            .unwrap_or_else(|_| ConnectionId::fallback("unknown")),
        connection_id: entry.connection_id.parse().ok(),
        model_id: entry
            .model_id
            .as_deref()
            .and_then(|model| model.parse().ok()),
        model: entry.model.clone(),
        reasoning,
    };

    let (session_snapshot, refreshed_entries, toggled_off) = {
        let mut session = deps.session_store.lock().await;
        // Toggle: pressing a shortcut key on the exact model+reasoning it
        // already points at clears it. Pressing it elsewhere reassigns the key.
        let already_bound = session.model_shortcut_binding(key).is_some_and(|bound| {
            let provider_id: ConnectionId = entry
                .provider_id
                .parse()
                .unwrap_or_else(|_| ConnectionId::fallback("unknown"));
            let model_id: Option<ModelId> = entry.model_id.as_deref().and_then(|m| m.parse().ok());
            bound.matches_selection(&provider_id, &entry.model, model_id.as_ref(), reasoning)
        });
        if already_bound {
            session.clear_model_shortcut_binding(key);
        } else {
            session.set_model_shortcut_binding(key, binding);
        }
        let refreshed_entries =
            refresh_model_picker_entries(&entries, &session, &deps.registry, &deps.model_catalog);
        app.sync_cached_model_choices(&session, &deps.registry, Some(&deps.model_catalog));
        (session.clone(), refreshed_entries, already_bound)
    };
    if let Err(err) = session_snapshot.save_async().await {
        let verb = if toggled_off { "clear" } else { "save" };
        app.reduce(AppAction::Core(CoreAction::CommandOutput {
            kind: CommandOutputKind::Error,
            text: format!(
                "Failed to {verb} model shortcut {}: {err}",
                key.as_command()
            ),
        }));
        return;
    }
    if let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
        entries, ..
    })) = &mut app.modal
    {
        *entries = refreshed_entries;
    }
}

pub(super) fn refresh_model_picker_entries(
    entries: &[crate::tui::pickers::ModelOption],
    session: &SessionStore,
    registry: &ProviderRegistry,
    catalog: &ModelCatalog,
) -> Vec<crate::tui::pickers::ModelOption> {
    entries
        .iter()
        .filter_map(|entry| {
            let factory = registry.lookup(&entry.provider_id)?;
            let metadata = factory.metadata();
            Some(crate::tui::pickers::ModelOption::from_provider_model(
                Some(catalog),
                &entry.provider_id,
                &entry.provider_label,
                session,
                metadata,
                entry.model.clone(),
            ))
        })
        .collect()
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Submit,
        )) => {
            submit_model_picker(app, deps.clone()).await;
        }
        AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::AssignShortcut(key),
        )) => {
            assign_model_picker_shortcut(app, deps.clone(), key).await;
        }
        AppAction::Effect(EffectAction::SubtaskOverrideModel) => {
            override_selected_subtask_model(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::ReturnToPickerParent) => {
            if let Some(parent) = app.modal_ui.picker_parent.take() {
                if matches!(
                    app.modal,
                    Some(ModalKind::Picker(
                        crate::tui::event::PickerModal::ThemePicker { .. }
                    ))
                ) {
                    theme::cancel_theme_picker(app);
                }
                if let ModalKind::Wizard(crate::tui::event::WizardModal::Onboarding {
                    step, ..
                }) = parent.as_ref()
                {
                    app.onboarding.first_run_step = Some(*step);
                }
                app.reduce(AppAction::Modal(ModalAction::OpenModal(*parent)));
            }
        }
        AppAction::Effect(EffectAction::ChooseModel) => {
            crate::tui::run::open_cached_model_picker(
                app,
                deps.session_store.clone(),
                deps.registry.clone(),
                deps.model_catalog.clone(),
            )
            .await;
        }
        AppAction::Effect(EffectAction::UseCodingModel) => {
            if app.active_mode() != crate::agent::AgentMode::Planning {
                return ControlFlow::Break(());
            }
            let target = deps
                .session_store
                .lock()
                .await
                .mode_model("coding")
                .map(str::to_owned);
            let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
                entries,
                state,
            })) = app.modal.as_ref()
            else {
                return ControlFlow::Break(());
            };
            if !matches!(state.target, crate::tui::app::ModelPickerTarget::Session) {
                return ControlFlow::Break(());
            }
            let selected = target
                .as_deref()
                .and_then(|target| {
                    entries.iter().find(|entry| {
                        entry.selection_input().as_deref() == Some(target)
                            || target.split_once(':').is_some_and(|(provider, model)| {
                                provider == entry.provider_id && entry.matches_model(model)
                            })
                    })
                })
                .cloned();
            if let Some(entry) = selected {
                let reasoning = entry.reasoning;
                select_session_model(app, deps, entry, reasoning, Default::default());
            } else {
                app.set_session_toast("No connected Coding model saved. Choose a model first.");
            }
        }
        AppAction::Effect(EffectAction::StartRefresh) => {
            start_refresh(app, deps.clone()).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
