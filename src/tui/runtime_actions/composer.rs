//! Composer runtime actions.

use super::*;
use crate::tui::event::ModalEvent;
use crate::tui::event::{EffectAction, ModalAction, PickerAction};

#[derive(Default)]
struct NoopSink;
impl crate::output::OutputSink for NoopSink {}

/// Clone the selected browser row so the modal borrow is released before the
/// caller mutates `app`.
pub(super) fn selected_browser_agent(app: &AppState) -> Option<AgentBrowserRow> {
    let ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser { rows, cursor }) =
        app.modal.as_ref()?
    else {
        return None;
    };
    let row = rows.get(*cursor)?;
    Some(row.clone())
}

pub(super) fn open_agent_composer_new(app: &mut AppState) {
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
        crate::tui::event::WizardModal::AgentComposer {
            state: Box::new(AgentComposerState::new()),
        },
    ))));
}

/// Open the shared model picker for one composer model-chain slot. The composer
/// is stashed and reopened when the picker submits or is cancelled.
pub(super) async fn open_model_picker_for_composer(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let on_model_field = matches!(
        app.modal.as_ref(),
        Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state }))
            if matches!(state.step, AgentComposerStep::Details)
                && matches!(
                    state.field,
                    AgentComposerField::Model | AgentComposerField::BackupModel
                )
    );
    if !on_model_field {
        return;
    }
    let entries = {
        let session = deps.session_store.lock().await;
        app.sync_cached_model_choices(&session, &deps.registry, Some(&deps.model_catalog));
        app.choices.cached_model_choices.clone()
    };
    // Stash the composer while the picker is open; the picker submit/cancel path
    // reopens it. Taking the modal here replaces it with the picker below.
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        app.modal.take()
    else {
        return;
    };
    let target = match state.field {
        AgentComposerField::Model => crate::tui::app::ModelPickerTarget::ComposerPrimary(state),
        AgentComposerField::BackupModel => {
            crate::tui::app::ModelPickerTarget::ComposerBackup(state)
        }
        _ => return,
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::ModelPicker {
            entries,
            state: crate::tui::app::ModelPickerState {
                target,
                ..Default::default()
            },
        },
    ))));
}

pub(super) async fn open_agent_composer_edit(app: &mut AppState) {
    let Some(row) = selected_browser_agent(app) else {
        return;
    };
    if let Some(id) = row.builtin_id {
        let Some(spec) = crate::tool::builtin_agents()
            .iter()
            .find(|spec| spec.id == id)
        else {
            return;
        };
        // `/agents` opens mid-run, and a running turn holds the agent lock for
        // its whole duration — locking here would freeze the TUI until the turn
        // ends. `app.resources.builtin_subagents` is the same shared `Arc<RwLock>` handle,
        // cloned into AppState at startup, so read it lock-free instead.
        let settings_handle = app.resources.builtin_subagents.clone();
        let settings = match effective_builtin_subagent_settings(
            &settings_handle,
            id,
            row.source_path.as_deref(),
        ) {
            Ok(settings) => settings,
            Err(err) => {
                push_command_message(
                    app,
                    CommandOutputKind::Error,
                    &format!("Failed to read legacy built-in settings: {err:#}"),
                );
                return;
            }
        };
        app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
            crate::tui::event::WizardModal::AgentComposer {
                state: Box::new(AgentComposerState::edit_builtin_subagent(
                    id,
                    spec.description,
                    spec.instructions(),
                    &settings,
                    row.source_path,
                )),
            },
        ))));
        return;
    }
    let Some(path) = row.source_path else {
        return;
    };
    let is_global = matches!(row.origin, AgentOrigin::Global);
    let loaded = tokio::task::spawn_blocking(move || load_composer_edit_state(&path, is_global))
        .await
        .map_err(|error| anyhow::anyhow!("agent read task failed: {error}"))
        .and_then(|result| result);
    match loaded {
        Ok(state) => app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Wizard(
            crate::tui::event::WizardModal::AgentComposer {
                state: Box::new(state),
            },
        )))),
        Err(err) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to open agent for editing: {err:#}"),
        ),
    }
}

pub(super) fn load_legacy_builtin_settings(
    path: &Path,
) -> anyhow::Result<crate::subagent::BuiltinSubagentSettings> {
    let content = std::fs::read_to_string(path)?;
    let parsed = crate::resource::frontmatter::parse_frontmatter::<
        crate::resource::frontmatter::AgentFrontmatter,
    >(&content)?;
    Ok(crate::subagent::BuiltinSubagentSettings {
        enabled: parsed.frontmatter.enabled,
        primary_model: parsed.frontmatter.model,
        primary_effort: parsed.frontmatter.effort,
        fallback_model: parsed.frontmatter.fallback_model,
        fallback_effort: parsed.frontmatter.fallback_effort,
    })
}

pub(super) fn effective_builtin_subagent_settings(
    handle: &crate::subagent::SharedBuiltinSubagentSettings,
    id: crate::subagent::BuiltinSubagentId,
    legacy_path: Option<&Path>,
) -> anyhow::Result<crate::subagent::BuiltinSubagentSettings> {
    if let Some(settings) = handle.get(id) {
        return Ok(settings);
    }
    legacy_path
        .map(load_legacy_builtin_settings)
        .transpose()
        .map(|settings| settings.unwrap_or_default())
}

pub(super) fn load_composer_edit_state(
    path: &Path,
    is_global: bool,
) -> anyhow::Result<AgentComposerState> {
    let content = std::fs::read_to_string(path)?;
    let parsed = crate::resource::frontmatter::parse_frontmatter::<
        crate::resource::frontmatter::AgentFrontmatter,
    >(&content)?;
    let mut state = AgentComposerState::edit(crate::tui::agent_composer::ExistingAgent {
        name: parsed.frontmatter.name,
        description: parsed.frontmatter.description,
        is_global,
        tools: parsed.frontmatter.tools.as_deref(),
        model: parsed.frontmatter.model.as_deref(),
        effort: parsed.frontmatter.effort.as_deref(),
        fallback_model: parsed.frontmatter.fallback_model.as_deref(),
        fallback_effort: parsed.frontmatter.fallback_effort.as_deref(),
        color: parsed.frontmatter.color.as_deref(),
        view: parsed.frontmatter.view.as_deref(),
        prompt: parsed.body,
        source_path: path.to_path_buf(),
    });
    // Preserve reserved frontmatter the composer doesn't surface, so an edit-save
    // never silently drops it.
    state.preserved_permission = parsed.frontmatter.permission;
    state.preserved_surface = parsed.frontmatter.surface;
    state.preserved_max_turns = parsed.frontmatter.max_turns;
    state.enabled = parsed.frontmatter.enabled;
    Ok(state)
}

pub(super) fn open_agent_delete_confirm(app: &mut AppState) {
    let Some(row) = selected_browser_agent(app) else {
        return;
    };
    if row.builtin_id.is_some() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "Built-in agents can't be deleted.",
        );
        return;
    }
    let Some(path) = row.source_path else {
        return;
    };
    app.reduce(AppAction::Modal(ModalAction::OpenModal(
        ModalKind::Confirm(crate::tui::event::ConfirmModal::AgentDelete {
            name: row.name,
            path,
        }),
    )));
}

pub(super) async fn submit_agent_delete_confirm(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::AgentDelete { name, path })) =
        app.modal.clone()
    else {
        return;
    };
    let delete_path = path.clone();
    let deleted =
        tokio::task::spawn_blocking(move || crate::resource::repository::remove_file(&delete_path))
            .await
            .map_err(|error| anyhow::anyhow!("agent delete task failed: {error}"))
            .and_then(|result| result.map_err(anyhow::Error::from));
    if let Err(err) = deleted {
        app.reduce(AppAction::Modal(ModalAction::CloseModal));
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to delete {name}: {err}"),
        );
        return;
    }
    reopen_agent_browser(app, &deps, 0).await;
}

/// Enable/disable the selected agent from the browser, keeping the cursor put.
///
/// - A custom agent flips the `enabled:` field in its own `.md`.
/// - A built-in updates its typed SQLite settings row, preserving its compiled
///   prompt, tools, limits, and delegated-only identity.
pub(super) async fn toggle_agent_enabled(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(row) = selected_browser_agent(app) else {
        return;
    };
    let cursor = match app.modal.as_ref() {
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser {
            cursor, ..
        })) => *cursor,
        _ => 0,
    };
    let toggled = if let Some(id) = row.builtin_id {
        // Lock-free: the browser is reachable while a turn is running, which
        // holds the agent lock for its whole duration. `app.resources.builtin_subagents`
        // is the same shared handle, so `upsert` still publishes to every live
        // holder (the delegated-agent tool, the composer).
        let handle = app.resources.builtin_subagents.clone();
        let mut settings =
            match effective_builtin_subagent_settings(&handle, id, row.source_path.as_deref()) {
                Ok(settings) => settings,
                Err(err) => {
                    push_command_message(
                        app,
                        CommandOutputKind::Error,
                        &format!("Failed to read legacy built-in settings: {err:#}"),
                    );
                    return;
                }
            };
        settings.enabled = !row.enabled;
        persist_builtin_subagent_settings(&deps.storage, &handle, id, settings).await
    } else {
        let Some(source_path) = row.source_path.clone() else {
            return;
        };
        let currently_enabled = row.enabled;
        tokio::task::spawn_blocking(move || {
            apply_custom_agent_enabled_toggle(&source_path, currently_enabled)
        })
        .await
        .map_err(|error| anyhow::anyhow!("agent toggle task failed: {error}"))
        .and_then(|result| result)
    };
    if let Err(err) = toggled {
        push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to toggle '{}': {err:#}", row.name),
        );
        return;
    }
    reopen_agent_browser(app, &deps, cursor).await;
}

/// Rewrite a custom definition's `enabled:` field without disturbing its body.
pub(super) fn apply_custom_agent_enabled_toggle(
    path: &Path,
    currently_enabled: bool,
) -> anyhow::Result<()> {
    crate::resource::repository::mutate_text(path, |content| {
        let content = content.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("agent definition no longer exists: {}", path.display()),
            )
        })?;
        let updated =
            crate::tui::agent_composer::set_enabled_in_markdown(content, !currently_enabled);
        Ok((
            crate::resource::repository::TextMutation::Replace(updated),
            (),
        ))
    })?;
    Ok(())
}

/// Persist first, then publish the new setting to every live agent-tool/editor
/// holder. A failed database write therefore cannot leave memory ahead of disk.
pub(super) async fn persist_builtin_subagent_settings(
    storage: &Storage,
    handle: &crate::subagent::SharedBuiltinSubagentSettings,
    id: crate::subagent::BuiltinSubagentId,
    settings: crate::subagent::BuiltinSubagentSettings,
) -> anyhow::Result<()> {
    storage
        .upsert_builtin_subagent_settings(id, &settings)
        .await?;
    handle.upsert(id, settings);
    Ok(())
}

/// Reload the shared registry from disk and rebuild the browser rows. Works
/// off the app's shared handles, never the agent lock — a running turn holds
/// that lock for its entire duration.
pub(super) async fn reload_agent_browser_rows(
    app: &AppState,
    deps: &RuntimeActionDeps,
) -> anyhow::Result<Vec<AgentBrowserRow>> {
    let handle = app.resources.custom_agents.clone();
    let builtin_settings = app.resources.builtin_subagents.snapshot();
    let project_root = deps.project_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        crate::resource::agent::reload_into(&handle, &project_root);
        browser_rows_with_settings(
            &crate::resource::agent::snapshot(&handle),
            &builtin_settings,
        )
    })
    .await
    .map_err(|error| anyhow::anyhow!("agent discovery task failed: {error}"))
}

pub(super) async fn reopen_agent_browser(
    app: &mut AppState,
    deps: &RuntimeActionDeps,
    cursor: usize,
) {
    match reload_agent_browser_rows(app, deps).await {
        Ok(rows) => {
            // The registry handle is already swapped; only the prompt's
            // Subagents index needs the agent. Mid-run the lock is held for
            // the whole turn, so defer to the next lock boundary.
            match deps.agent.try_lock() {
                Ok(mut agent) => agent.refresh_agents_index(),
                Err(_) => app.resources.agents_index_refresh_pending = true,
            }
            normalize_active_persona_after_agent_reload(app);
            let cursor = cursor.min(rows.len().saturating_sub(1));
            app.reduce(AppAction::Modal(ModalAction::OpenModal(
                ModalKind::Manager(crate::tui::event::ManagerModal::AgentBrowser { rows, cursor }),
            )));
        }
        Err(error) => push_command_message(
            app,
            CommandOutputKind::Error,
            &format!("Failed to reload agents: {error:#}"),
        ),
    }
}

pub(super) fn normalize_active_persona_after_agent_reload(app: &mut AppState) {
    let Some(name) = app.persona.active_persona.custom_name() else {
        return;
    };
    let custom = crate::resource::agent::snapshot(&app.resources.custom_agents);
    let still_selectable = custom.get(name).is_some_and(|def| {
        def.enabled && def.allows_mode() && !crate::tool::is_builtin_agent(&def.name)
    });
    if !still_selectable {
        app.persona.active_persona = crate::agent::ActivePersona::default();
    }
}

/// Returns `true` when the submit was fully handled here (the `Review` commit);
/// `false` for earlier steps, which the reducer advances.
pub(super) async fn submit_agent_composer(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) -> bool {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        app.modal.as_ref()
    else {
        return true;
    };
    if state.generating {
        return true;
    }
    if !matches!(state.step, AgentComposerStep::Review) {
        return false;
    }
    commit_agent_composer(app, deps).await;
    true
}

pub(super) async fn commit_agent_composer(app: &mut AppState, deps: Arc<RuntimeActionDeps>) {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        app.modal.as_ref()
    else {
        return;
    };
    if let Err(message) = state.validate_for_save() {
        if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            &mut app.modal
        {
            state.error = Some(message);
        }
        return;
    }
    if let Some((id, settings)) = state.builtin_subagent_settings() {
        // Same shared handle as the agent's, read lock-free. Persist before
        // publishing so later subagent launches observe durable settings while
        // already-running subagents keep their launch-time configuration.
        let handle = app.resources.builtin_subagents.clone();
        if let Err(err) =
            persist_builtin_subagent_settings(&deps.storage, &handle, id, settings).await
        {
            if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer {
                state,
            })) = &mut app.modal
            {
                state.error = Some(format!("Failed to save built-in settings: {err:#}"));
            }
            return;
        }
        reopen_agent_browser(app, &deps, 0).await;
        return;
    }

    let markdown = state.render_agent_md();
    let path = agent_file_path(state, deps.storage.home_dir(), &deps.project_root);
    let previous_path = state.edit_target.source_path().map(Path::to_path_buf);

    let write_path = path.clone();
    let write = tokio::task::spawn_blocking(move || {
        crate::resource::repository::save_agent(previous_path.as_deref(), &write_path, &markdown)
    })
    .await
    .map_err(|error| anyhow::anyhow!("agent save task failed: {error}"))
    .and_then(|result| result.map_err(anyhow::Error::from));
    if let Err(err) = write {
        if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            &mut app.modal
        {
            state.error = Some(format!("Failed to write {}: {err}", path.display()));
        }
        return;
    }
    reopen_agent_browser(app, &deps, 0).await;
}

pub(super) fn start_agent_composer_extend_description(
    app: &mut AppState,
    deps: Arc<RuntimeActionDeps>,
) {
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        app.modal.as_ref()
    else {
        return;
    };
    if state.generating || !matches!(state.step, AgentComposerStep::Prompt) {
        return;
    }
    if state.description.text.trim().is_empty() {
        if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            &mut app.modal
        {
            state.error = Some("Add a description first, then extend it.".to_string());
        }
        return;
    }
    let (system, user) = state.description_extension_messages();
    let model = state.selected_model().map(str::to_string);
    let request_id = app.next_local_model_wizard_request_id();
    if let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
        &mut app.modal
    {
        state.mark_generating(request_id);
    }

    let registry = deps.registry.clone();
    let session_store = deps.session_store.clone();
    let catalog = deps.model_catalog.clone();
    let sender = deps.runtime_sender.clone();
    spawn_panicked(async move {
        let result =
            extend_agent_description(&registry, &session_store, &catalog, model, system, user)
                .await
                .map_err(|err| {
                    crate::tui::event::UiError::new(
                        "Description extension failed",
                        format!("{err:#}"),
                    )
                });
        let _ = sender.send(RuntimeEvent::Modal(
            ModalEvent::ComposerDescriptionExtended { request_id, result },
        ));
    });
}

pub(super) async fn extend_agent_description(
    registry: &ProviderRegistry,
    session_store: &Mutex<SessionStore>,
    catalog: &ModelCatalog,
    model: Option<String>,
    system: String,
    user: String,
) -> anyhow::Result<String> {
    use async_openai::types::chat::{
        ChatCompletionRequestMessage, ChatCompletionRequestSystemMessageArgs,
        ChatCompletionRequestUserMessageArgs,
    };

    let provider = {
        let session = session_store.lock().await;
        build_provider_for_optional_model(registry, &session, Some(catalog), model.as_deref())
    };
    let messages = vec![
        ChatCompletionRequestMessage::System(
            ChatCompletionRequestSystemMessageArgs::default()
                .content(system)
                .build()?,
        ),
        ChatCompletionRequestMessage::User(
            ChatCompletionRequestUserMessageArgs::default()
                .content(user)
                .build()?,
        ),
    ];
    let sink: crate::output::SharedSink = Arc::new(NoopSink);
    let response = provider
        .chat_stream(
            &messages,
            &[],
            tokio_util::sync::CancellationToken::new(),
            sink,
        )
        .await?;
    let content = response.content.trim().to_string();
    if content.is_empty() {
        anyhow::bail!("the model returned an empty prompt");
    }
    Ok(content)
}

pub(super) async fn dispatch(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let app = &mut *context.app;
    let deps = &context.deps;
    match action {
        AppAction::Picker(PickerAction::AgentComposer(
            crate::tui::event::AgentComposerAction::Submit,
        )) => {
            if !submit_agent_composer(app, deps.clone()).await {
                return ControlFlow::Continue(AppAction::Picker(PickerAction::AgentComposer(
                    crate::tui::event::AgentComposerAction::Submit,
                )));
            }
        }
        AppAction::Picker(PickerAction::AgentComposer(
            crate::tui::event::AgentComposerAction::ExtendDescription,
        )) => {
            start_agent_composer_extend_description(app, deps.clone());
        }
        AppAction::Picker(PickerAction::AgentComposer(
            crate::tui::event::AgentComposerAction::OpenModelPicker,
        )) => {
            open_model_picker_for_composer(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::AgentBrowserAdd) => {
            open_agent_composer_new(app);
        }
        AppAction::Effect(EffectAction::AgentBrowserEdit) => {
            open_agent_composer_edit(app).await;
        }
        AppAction::Effect(EffectAction::AgentBrowserDelete) => {
            open_agent_delete_confirm(app);
        }
        AppAction::Effect(EffectAction::AgentBrowserToggleEnabled) => {
            toggle_agent_enabled(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::AgentDeleteConfirmSubmit) => {
            submit_agent_delete_confirm(app, deps.clone()).await;
        }
        AppAction::Effect(EffectAction::AgentDeleteConfirmCancel) => {
            reopen_agent_browser(app, deps.as_ref(), 0).await;
        }
        action => return ControlFlow::Continue(action),
    }
    ControlFlow::Break(())
}
