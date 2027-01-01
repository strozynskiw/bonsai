use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use tokio::sync::{Mutex, mpsc};

use crate::agent::{Agent, ContextControlAction};
use crate::background::BackgroundTaskRegistry;
use crate::commands::{
    McpCommandRequest, apply_mcp_command, authorize_provider_with_input_as_current,
};
use crate::interaction::{
    EscalationDecision, InteractionAnswer, InteractionOutcome, InteractionService,
    PermissionDecision,
};
use crate::memory::entry::MemoryTier;
use crate::model_catalog::{ConnectionId, ModelCatalog, ModelId};
use crate::model_resolution::build_provider_for_optional_model;
use crate::model_role::{ModelShortcutBinding, ModelShortcutKey};
use crate::output::SharedSink;
use crate::plan::SharedPlanStore;
use crate::provider::{AuthInput, AuthRequirement, ProviderRegistry};
use crate::resource::skill::SkillScope;
use crate::session::SessionStore;
use crate::storage::Storage;
use crate::todo::SharedTodoStore;
use crate::tool::SharedActiveSessionId;
use crate::tui::agent_composer::{
    AgentBrowserRow, AgentComposerField, AgentComposerState, AgentComposerStep, AgentOrigin,
    agent_file_path, browser_rows_with_settings,
};
use crate::tui::app::AppState;
use crate::tui::event::{
    AppAction, BusyCommandAction, CommandOutcomeEvent, CommandOutputEvent, CommandOutputKind,
    Focus, ModalKind, PromptDecision, PromptFamily, ProviderRunSelection, RuntimeEvent, TaskState,
};
use crate::tui::local_model_wizard::{LocalModelWizardState, LocalModelWizardStep};
use crate::tui::mcp::McpServerStateKind;
use crate::tui::pickers::{ModelOption, ModelSelection, ProviderSelection};
use crate::tui::run::{
    PersistenceCommandDeps, PersistenceCommandState, ReviewCanvasPreflightDeps,
    apply_context_control_action, apply_non_idle_read_only_command, clear_canvas_plan,
    delete_saved_plan_from_picker, implement_plan, implement_plan_with_context,
    mark_started_saved_plan, non_empty_trimmed, open_background_task_list,
    open_context_modal_with_preview, open_saved_plan, persist_current_theme, push_command_message,
    report_auto_theme, review_changes, run_plan_in_parallel, start_delete_selected_background_task,
    switch_model_selection, undo_context_edit,
};
use crate::tui::task::{CommandTaskDeps, TaskController};

mod authorization;
mod clipboard;
mod completion;
mod composer;
mod context;
mod execution;
mod finish;
mod local_models;
mod mcp;
mod memory;
mod models;
mod onboarding;
mod permissions;
mod prompts;
mod providers;
mod sessions;
mod settings;
mod skills;
mod theme;

pub(super) use clipboard::paste_from_clipboard;
use completion::{
    AppliedAction, CatalogAction, CatalogResources, failed_action, selection_for_session,
};
pub(in crate::tui) use finish::{open_finish, open_publish};
pub(crate) use onboarding::open_first_run_step;
pub(super) use permissions::open_permissions_manager;
pub(in crate::tui) use providers::handle_providers_command;

#[derive(Clone)]
pub(super) struct RuntimeActionDeps {
    pub(super) interaction: Arc<InteractionService>,
    pub(super) runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
    pub(super) agent: Arc<Mutex<Agent>>,
    /// Direct memory-service handle: memory-manager actions must not lock the
    /// agent (held for a run's whole duration), or Space/delete/save in a
    /// mid-run modal would freeze the event loop until the run finishes.
    pub(super) memory: Option<Arc<crate::memory::MemoryService>>,
    /// Shared approval-level holder, cycled by the `CycleApprovalLevel` keybind
    /// (Alt+M) without locking the agent mid-turn.
    pub(super) yolo_mode: crate::yolo::YoloMode,
    pub(super) session_store: Arc<Mutex<SessionStore>>,
    /// The bash command and web-domain permission managers, cloned in so the
    /// `/permissions` manager modal can delete rules without locking the agent.
    pub(super) permissions: crate::permissions::PermissionManager,
    pub(super) domain_permissions: crate::permissions::PermissionManager,
    pub(super) registry: Arc<ProviderRegistry>,
    pub(super) model_catalog: Arc<ModelCatalog>,
    pub(super) storage: Storage,
    pub(super) project_root: std::path::PathBuf,
    pub(super) session_project_root: std::path::PathBuf,
    pub(super) active_session_id: SharedActiveSessionId,
    pub(super) todo_store: SharedTodoStore,
    pub(super) plan_store: SharedPlanStore,
    pub(super) sink: SharedSink,
    pub(super) background_tasks: Arc<BackgroundTaskRegistry>,
    pub(super) terminals: Arc<crate::terminal::TerminalRegistry>,
    pub(super) peer_bus: Option<Arc<crate::peer::PeerBus>>,
}

impl std::fmt::Debug for RuntimeActionDeps {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeActionDeps")
            .field("project_root", &self.project_root)
            .field("session_project_root", &self.session_project_root)
            .finish_non_exhaustive()
    }
}

impl RuntimeActionDeps {
    /// Replace the catalog for subsequent actions; in-flight actions retain their snapshot.
    pub(super) fn replace_catalog(
        current: &mut Arc<Self>,
        registry: Arc<ProviderRegistry>,
        model_catalog: Arc<ModelCatalog>,
    ) {
        let current = Arc::make_mut(current);
        current.registry = registry;
        current.model_catalog = model_catalog;
    }

    fn command_task_deps(
        &self,
        credential_persistence: crate::session::CredentialPersistence,
        active_mode: Option<crate::agent::AgentMode>,
    ) -> CommandTaskDeps {
        CommandTaskDeps {
            agent: self.agent.clone(),
            session_store: self.session_store.clone(),
            project_root: self.project_root.to_path_buf(),
            registry: self.registry.clone(),
            model_catalog: self.model_catalog.clone(),
            storage: Some(self.storage.clone()),
            credential_persistence,
            active_mode,
        }
    }

    fn persistence_deps(&self) -> PersistenceCommandDeps<'_> {
        PersistenceCommandDeps {
            storage: &self.storage,
            agent: self.agent.clone(),
            memory: self.memory.clone(),
            session_store: self.session_store.clone(),
            registry: self.registry.clone(),
            model_catalog: self.model_catalog.clone(),
            todo_store: self.todo_store.clone(),
            plan_store: self.plan_store.clone(),
            project_root: &self.session_project_root,
            active_session_id: self.active_session_id.clone(),
        }
    }
}

/// Spawn a fire-and-forget future, logging any panic instead of silently
/// swallowing it. Use for short-lived dispatch spawns whose handles are not
/// tracked.
pub(super) fn spawn_panicked(future: impl std::future::Future<Output = ()> + Send + 'static) {
    tokio::spawn(async move {
        if let Err(panic) = std::panic::AssertUnwindSafe(future).catch_unwind().await {
            tracing::error!(?panic, "runtime action panicked");
        }
    });
}

struct ActionContext<'a, 'state> {
    app: &'a mut AppState,
    tasks: &'a mut TaskController,
    deps: Arc<RuntimeActionDeps>,
    state: &'a mut PersistenceCommandState<'state>,
}

#[derive(Debug)]
pub(super) enum RuntimeActionResult {
    Handled,
    Unhandled(Box<AppAction>),
}

pub(super) async fn handle_runtime_action(
    action: AppAction,
    app: &mut AppState,
    tasks: &mut TaskController,
    deps: Arc<RuntimeActionDeps>,
    state: &mut PersistenceCommandState<'_>,
) -> RuntimeActionResult {
    let mut context = ActionContext {
        app,
        tasks,
        deps,
        state,
    };
    match dispatch_all(action, &mut context).await {
        ControlFlow::Break(()) => RuntimeActionResult::Handled,
        ControlFlow::Continue(action) => RuntimeActionResult::Unhandled(Box::new(action)),
    }
}

async fn dispatch_all(
    action: AppAction,
    context: &mut ActionContext<'_, '_>,
) -> ControlFlow<(), AppAction> {
    let action = context::dispatch(action, context).await?;
    let action = settings::dispatch(action, context).await?;
    let action = onboarding::dispatch(action, context).await?;
    let action = permissions::dispatch(action, context).await?;
    let action = clipboard::dispatch(action, context).await?;
    let action = prompts::dispatch(action, context).await?;
    let action = theme::dispatch(action, context).await?;
    let action = mcp::dispatch(action, context).await?;
    let action = authorization::dispatch(action, context).await?;
    let action = local_models::dispatch(action, context).await?;
    let action = composer::dispatch(action, context).await?;
    let action = skills::dispatch(action, context).await?;
    let action = models::dispatch(action, context).await?;
    let action = finish::dispatch(action, context).await?;
    let action = execution::dispatch(action, context).await?;
    let action = sessions::dispatch(action, context).await?;
    let action = memory::dispatch(action, context).await?;
    let action = providers::dispatch(action, context).await?;
    ControlFlow::Continue(action)
}

#[cfg(test)]
mod tests {
    use crate::tui::event::ModalAction;

    use super::composer::{
        apply_custom_agent_enabled_toggle, effective_builtin_subagent_settings,
        load_composer_edit_state, normalize_active_persona_after_agent_reload,
        persist_builtin_subagent_settings,
    };
    use super::models::submit_composer_model_picker;
    use super::onboarding::skip_first_run;
    use super::prompts::{respond_to_question_submit, respond_to_sandbox_escalation};
    use super::settings::apply_mode_picker_axis;
    use super::*;
    use crate::sandbox::CommandSandbox;
    use crate::tui::app::AppState;
    use crate::tui::event::{MODE_AXES, ModalKind, ModeAxisId, ModeRow};
    use crate::yolo::YoloMode;

    #[tokio::test]
    async fn skipping_setup_returns_to_the_composer_and_persists_without_saving_a_choice() {
        use crate::onboarding::{FirstRunStep, initial_step};

        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let mut app = crate::tui::test_utils::app();
        open_first_run_step(&mut app, FirstRunStep::Provider);
        app.reduce(AppAction::Modal(ModalAction::OnboardingMove(1)));

        skip_first_run(&mut app, &fixture.storage).await;

        assert_eq!(app.focus, Focus::Input);
        assert!(app.modal.is_none());
        assert!(app.onboarding.first_run_step.is_none());
        let persisted = fixture.storage.first_run_progress().await.unwrap();
        assert_eq!(initial_step(persisted, false, false), None);
        assert_eq!(
            fixture.storage.credential_persistence().await.unwrap(),
            None
        );
    }

    /// Build the value row for `axis` with `current` set to `idx`. The
    /// resulting picker state matches what `seed_mode_picker_rows` produces
    /// in production.
    fn value_row_for(axis: ModeAxisId, idx: usize) -> ModeRow {
        let def = MODE_AXES
            .iter()
            .flat_map(|a| a.values.iter())
            .find(|v| v.axis == axis)
            .expect("axis not declared in MODE_AXES");
        ModeRow::Value {
            axis,
            key: def.key,
            values: def.values,
            current: idx,
            note: None,
        }
    }

    fn app_with_picker(rows: Vec<ModeRow>) -> AppState {
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.sandbox = Some(CommandSandbox::disabled());
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModePicker { rows, cursor: 0 },
        ));
        app
    }

    fn image_clipboard(app: &mut AppState) {
        use crate::copy::ClipboardImage;
        use crate::copy::test_support::fake_clipboard_with_image;
        app.set_clipboard(fake_clipboard_with_image(ClipboardImage {
            width: 2,
            height: 2,
            rgba: vec![255u8; 2 * 2 * 4],
        }));
    }

    fn composer_model_option(model: &str) -> ModelOption {
        let mut option = crate::tui::test_utils::model_option("codex", "Codex", model);
        option.supported_reasoning = vec![
            crate::provider::ReasoningSelection::Low,
            crate::provider::ReasoningSelection::High,
        ];
        option
    }

    #[test]
    fn composer_picker_reset_clears_only_targeted_slot() {
        let mut app = AppState::new("codex", "session".to_string(), ".".to_string(), None);
        let mut state = AgentComposerState::new();
        state.field = AgentComposerField::BackupModel;
        state.model.set_text("codex:primary".to_string());
        state.effort_index = 4;
        state.fallback_model.set_text("codex:backup".to_string());
        state.fallback_effort_index = 2;
        let mut picker = crate::tui::app::ModelPickerState {
            target: crate::tui::app::ModelPickerTarget::ComposerBackup(Box::new(state)),
            ..Default::default()
        };
        picker.cursor = 0;

        let selection = super::models::composer_selection(&picker, &[]).unwrap();
        submit_composer_model_picker(&mut app, picker.target, selection);

        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            app.modal.as_ref()
        else {
            panic!("composer should reopen after reset");
        };
        assert_eq!(state.selected_model(), Some("codex:primary"));
        assert_eq!(state.selected_effort(), Some("high"));
        assert_eq!(state.selected_fallback_model(), None);
        assert_eq!(state.selected_fallback_effort(), None);
    }

    #[test]
    fn composer_picker_submit_writes_reasoning_only_to_targeted_slot() {
        let mut app = AppState::new("codex", "session".to_string(), ".".to_string(), None);
        let mut state = AgentComposerState::new();
        state.field = AgentComposerField::Model;
        state.model.set_text("codex:primary".to_string());
        state.effort_index = 2;
        state
            .fallback_model
            .set_text("codex:old-backup".to_string());
        state.fallback_effort_index = 4;
        let mut picker = crate::tui::app::ModelPickerState {
            target: crate::tui::app::ModelPickerTarget::ComposerBackup(Box::new(state)),
            ..Default::default()
        };
        picker.cursor = 1;
        picker.reasoning_cursor = 2;
        let entries = vec![composer_model_option("new-backup")];

        let selection = super::models::composer_selection(&picker, &entries).unwrap();
        submit_composer_model_picker(&mut app, picker.target, selection);

        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            app.modal.as_ref()
        else {
            panic!("composer should reopen after selection");
        };
        assert_eq!(state.selected_model(), Some("codex:primary"));
        assert_eq!(state.selected_effort(), Some("low"));
        assert_eq!(state.selected_fallback_model(), Some("codex:new-backup"));
        assert_eq!(state.selected_fallback_effort(), Some("high"));
    }

    #[test]
    fn agent_toggle_atomically_updates_custom_definition() {
        let home = tempfile::TempDir::new().unwrap();
        let path = home.path().join("agents/custom.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "---\nname: custom\ndescription: test\nenabled: true\n---\nprompt\n",
        )
        .unwrap();

        apply_custom_agent_enabled_toggle(&path, true).unwrap();

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("enabled: false"));
        assert!(content.ends_with("prompt\n"));
        assert!(
            std::fs::read_dir(path.parent().unwrap())
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("resource"))
        );
    }

    #[test]
    fn builtin_editor_preserves_compiled_identity_and_only_exposes_settings() {
        let spec = crate::tool::builtin_agents()
            .iter()
            .find(|spec| spec.name == "explore")
            .unwrap();
        let settings = crate::subagent::BuiltinSubagentSettings {
            enabled: false,
            primary_model: Some("f".to_string()),
            primary_effort: Some("low".to_string()),
            fallback_model: None,
            fallback_effort: None,
        };
        let state = AgentComposerState::edit_builtin_subagent(
            spec.id,
            spec.description,
            spec.instructions(),
            &settings,
            Some(std::path::PathBuf::from("agents/explore.md")),
        );

        assert!(state.is_builtin_subagent());
        assert_eq!(state.display_name(), "explore");
        assert_eq!(state.prompt.text, spec.instructions());
        assert_eq!(state.builtin_subagent_settings(), Some((spec.id, settings)));
    }

    #[tokio::test]
    async fn builtin_setting_save_commits_database_before_live_registry() {
        let fixture = crate::storage::test_utils::TestStorage::new().await;
        let handle = crate::subagent::SharedBuiltinSubagentSettings::default();
        let id = crate::subagent::BuiltinSubagentId::Research;
        let settings = crate::subagent::BuiltinSubagentSettings {
            enabled: false,
            primary_model: Some("f".to_string()),
            primary_effort: Some("low".to_string()),
            fallback_model: Some("codex:openai/gpt-5.5".to_string()),
            fallback_effort: Some("high".to_string()),
        };

        persist_builtin_subagent_settings(&fixture.storage, &handle, id, settings.clone())
            .await
            .unwrap();

        assert_eq!(handle.get(id), Some(settings.clone()));
        assert_eq!(
            fixture
                .storage
                .load_builtin_subagent_settings()
                .await
                .unwrap()
                .get(&id),
            Some(&settings)
        );
        assert!(
            !fixture
                .storage
                .home_dir()
                .join("agents/research.md")
                .exists(),
            "database-backed built-in settings must not materialize Markdown"
        );

        let invalid_id = crate::subagent::BuiltinSubagentId::Review;
        let invalid = crate::subagent::BuiltinSubagentSettings {
            primary_effort: Some("high".to_string()),
            ..crate::subagent::BuiltinSubagentSettings::default()
        };
        assert!(
            persist_builtin_subagent_settings(&fixture.storage, &handle, invalid_id, invalid)
                .await
                .is_err()
        );
        assert_eq!(
            handle.get(invalid_id),
            None,
            "failed disk write must not change the live registry"
        );
    }

    #[test]
    fn effective_builtin_settings_migrate_legacy_model_but_database_wins() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("explore.md");
        std::fs::write(
            &path,
            "---\nname: explore\ndescription: legacy\nenabled: false\nmodel: legacy-model\neffort: low\n---\nCUSTOM PROMPT",
        )
        .unwrap();
        let id = crate::subagent::BuiltinSubagentId::Explore;
        let handle = crate::subagent::SharedBuiltinSubagentSettings::default();

        let legacy = effective_builtin_subagent_settings(&handle, id, Some(&path)).unwrap();
        assert!(!legacy.enabled);
        assert_eq!(legacy.primary_model.as_deref(), Some("legacy-model"));
        assert_eq!(legacy.primary_effort.as_deref(), Some("low"));

        let persisted = crate::subagent::BuiltinSubagentSettings {
            primary_model: Some("persisted-model".to_string()),
            ..crate::subagent::BuiltinSubagentSettings::default()
        };
        handle.upsert(id, persisted.clone());
        assert_eq!(
            effective_builtin_subagent_settings(&handle, id, Some(&path)).unwrap(),
            persisted
        );
    }

    #[test]
    fn custom_edit_round_trip_preserves_disabled_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("disabled.md");
        std::fs::write(
            &path,
            "---\nname: disabled\ndescription: test\nenabled: false\nsurface: [subagent]\n---\nprompt",
        )
        .unwrap();

        let state = load_composer_edit_state(&path, true).unwrap();
        let parsed = crate::resource::frontmatter::parse_frontmatter::<
            crate::resource::frontmatter::AgentFrontmatter,
        >(&state.render_agent_md())
        .unwrap();

        assert!(!parsed.frontmatter.enabled);
    }

    #[test]
    fn agent_reload_falls_back_when_active_persona_is_no_longer_selectable() {
        let dir = tempfile::TempDir::new().unwrap();
        let agents_dir = dir.path().join(".bonsai/agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("helper.md"),
            "---\nname: helper\ndescription: test\nenabled: false\nsurface: [mode]\n---\nprompt",
        )
        .unwrap();
        let registry =
            crate::resource::agent::AgentRegistry::load_from(dir.path(), &dir.path().join("home"));
        let mut app = AppState::new("codex", "model".to_string(), ".".to_string(), None);
        app.resources.custom_agents = crate::resource::agent::shared_registry(registry);
        app.persona.active_persona = crate::agent::ActivePersona::Custom("helper".to_string());

        normalize_active_persona_after_agent_reload(&mut app);

        assert_eq!(
            app.persona.active_persona,
            crate::agent::ActivePersona::Builtin(crate::agent::AgentMode::Coding)
        );
    }

    #[test]
    fn paste_from_clipboard_makes_image_chip_for_vision_model() {
        use crate::tui::app::ChipPayload;
        use crate::tui::event::Focus;

        // Codex declares vision support at the provider level.
        let mut app = AppState::new("codex", "gpt-5.5".to_string(), ".".to_string(), None);
        app.focus = Focus::Input;
        image_clipboard(&mut app);
        let registry = ProviderRegistry::default_registry();

        paste_from_clipboard(&mut app, &registry, None);

        assert_eq!(app.composer.chips.len(), 1);
        assert!(matches!(
            app.composer.chips[0].payload,
            ChipPayload::Image { .. }
        ));
    }

    #[test]
    fn paste_from_clipboard_refuses_image_for_non_vision_model() {
        use crate::tui::event::Focus;

        // OpenCode has no vision flag and no catalog entry here.
        let mut app = AppState::new("opencode", "qwen3.7-max".to_string(), ".".to_string(), None);
        app.focus = Focus::Input;
        image_clipboard(&mut app);
        let registry = ProviderRegistry::default_registry();

        paste_from_clipboard(&mut app, &registry, None);

        assert!(app.composer.chips.is_empty());
    }

    #[tokio::test]
    async fn cycling_autonomy_writes_through_yolo_and_mirrors_into_view() {
        let mut app = app_with_picker(vec![value_row_for(ModeAxisId::Autonomy, 0)]);
        let yolo = YoloMode::with_level(crate::tool::ApprovalLevel::Balanced);
        let storage = crate::storage::test_utils::TestStorage::new().await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::Autonomy,
            "ask",
            &yolo,
            &storage.storage,
        )
        .await;
        assert_eq!(yolo.level(), crate::tool::ApprovalLevel::Ask);
        assert_eq!(app.modes.approval_level, crate::tool::ApprovalLevel::Ask);
        assert_eq!(
            storage.storage.approval_level().await.unwrap(),
            Some(crate::tool::ApprovalLevel::Ask)
        );
    }

    #[tokio::test]
    async fn cycling_self_review_mirrors_into_view() {
        let mut app = app_with_picker(vec![value_row_for(ModeAxisId::SelfReview, 0)]);
        let yolo = YoloMode::default();
        let storage = crate::storage::test_utils::TestStorage::new().await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SelfReview,
            "ask",
            &yolo,
            &storage.storage,
        )
        .await;
        assert_eq!(
            app.modes.self_review_mode,
            crate::self_review::SelfReviewMode::Ask
        );
    }

    #[tokio::test]
    async fn successful_mode_picker_cycles_do_not_append_status_to_transcript() {
        let mut app = app_with_picker(vec![
            value_row_for(ModeAxisId::Autonomy, 0),
            value_row_for(ModeAxisId::SelfReview, 0),
            value_row_for(ModeAxisId::SandboxConfinement, 0),
            value_row_for(ModeAxisId::SandboxNetwork, 0),
        ]);
        let yolo = YoloMode::with_level(crate::tool::ApprovalLevel::Balanced);
        let storage = crate::storage::test_utils::TestStorage::new().await;

        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::Autonomy,
            "yolo",
            &yolo,
            &storage.storage,
        )
        .await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SelfReview,
            "on",
            &yolo,
            &storage.storage,
        )
        .await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxConfinement,
            "off",
            &yolo,
            &storage.storage,
        )
        .await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxNetwork,
            "allow",
            &yolo,
            &storage.storage,
        )
        .await;

        assert!(app.transcript.is_empty());
    }

    #[test]
    fn provider_builtin_detection_covers_catalog_builtins() {
        let codex = "codex".parse().unwrap();
        let openai_compatible = "openai-compatible".parse().unwrap();
        let custom = "local-example".parse().unwrap();

        assert!(super::providers::provider_is_builtin(&codex));
        assert!(super::providers::provider_is_builtin(&openai_compatible));
        assert!(!super::providers::provider_is_builtin(&custom));
    }

    #[tokio::test]
    async fn cycling_confinement_calls_sandbox_set_enabled() {
        let mut app = app_with_picker(vec![value_row_for(ModeAxisId::SandboxConfinement, 0)]);
        let sandbox = CommandSandbox::disabled();
        app.sandbox = Some(sandbox.clone());
        let yolo = YoloMode::default();
        let storage = crate::storage::test_utils::TestStorage::new().await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxConfinement,
            "on",
            &yolo,
            &storage.storage,
        )
        .await;
        // Disabled() sandbox uses Unavailable backend, so the runtime path
        // refuses with an error -- it does NOT enable confinement.
        assert!(
            !sandbox.is_enabled(),
            "Unavailable backend should refuse enable"
        );
        // Available backend flips the flag:
        let backend = crate::sandbox::detect_backend();
        let tmp = tempfile::tempdir().unwrap();
        let available = CommandSandbox::new(backend, tmp.path());
        app.sandbox = Some(available.clone());
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxConfinement,
            "on",
            &yolo,
            &storage.storage,
        )
        .await;
        if available.backend().is_available() {
            assert!(available.is_enabled());
            assert_eq!(storage.storage.sandbox_enabled().await.unwrap(), Some(true));
        }
    }

    #[tokio::test]
    async fn cycling_network_calls_sandbox_set_deny_network() {
        let mut app = app_with_picker(vec![value_row_for(ModeAxisId::SandboxNetwork, 0)]);
        let yolo = YoloMode::default();
        // Unavailable backend refuses the deny (it would be unenforced) — same
        // guard as confinement.
        let unavailable = CommandSandbox::disabled();
        app.sandbox = Some(unavailable.clone());
        let storage = crate::storage::test_utils::TestStorage::new().await;
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxNetwork,
            "deny",
            &yolo,
            &storage.storage,
        )
        .await;
        assert!(
            !unavailable.deny_network(),
            "unavailable backend should refuse network deny"
        );

        // Available backend flips the flag (and `allow` always clears it).
        let backend = crate::sandbox::detect_backend();
        let tmp = tempfile::tempdir().unwrap();
        let available = CommandSandbox::new(backend, tmp.path());
        app.sandbox = Some(available.clone());
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::SandboxNetwork,
            "deny",
            &yolo,
            &storage.storage,
        )
        .await;
        if available.backend().is_available() {
            assert!(available.deny_network());
            assert_eq!(
                storage.storage.sandbox_network_mode().await.unwrap(),
                Some(crate::sandbox::NetworkMode::Deny)
            );
            apply_mode_picker_axis(
                &mut app,
                ModeAxisId::SandboxNetwork,
                "allow",
                &yolo,
                &storage.storage,
            )
            .await;
            assert!(!available.deny_network());
            assert_eq!(
                storage.storage.sandbox_network_mode().await.unwrap(),
                Some(crate::sandbox::NetworkMode::Allow)
            );
        }
    }

    /// Regression guard: the runtime handler must read the focused row's
    /// *current* label, not the axis default. A pure ModeAxisId dispatch
    /// without consulting the row would silently re-write the holder to
    /// the wrong value when the user re-opens the picker mid-cycle.
    #[tokio::test]
    async fn cycle_handler_reads_label_from_focused_row_not_axis_default() {
        let mut app = app_with_picker(vec![value_row_for(ModeAxisId::Autonomy, 4)]);
        let yolo = YoloMode::with_level(crate::tool::ApprovalLevel::Ask);
        let storage = crate::storage::test_utils::TestStorage::new().await;
        // Index 4 = Yolo in our cycle order.
        apply_mode_picker_axis(
            &mut app,
            ModeAxisId::Autonomy,
            "yolo",
            &yolo,
            &storage.storage,
        )
        .await;
        assert_eq!(yolo.level(), crate::tool::ApprovalLevel::Yolo);
    }

    /// Drive one full sandbox-escape decision through the real
    /// [`InteractionService`]: a tool-side requester blocks on `request`,
    /// the UI answers via `respond_to_sandbox_escalation`, and the decision
    /// arrives back at the requester.
    async fn deliver_escalation_decision(
        decision: EscalationDecision,
    ) -> (AppState, InteractionOutcome) {
        let (service, mut rx) = InteractionService::new();
        let service = Arc::new(service);
        let requester = {
            let service = service.clone();
            tokio::spawn(async move {
                match std::panic::AssertUnwindSafe(async {
                    service
                        .request(|request_id| {
                            crate::interaction::InteractionRequest::SandboxEscalation {
                                request_id,
                                command: "rm -rf target".to_string(),
                                origin: None,
                                kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
                            }
                        })
                        .await
                })
                .catch_unwind()
                .await
                {
                    Ok(result) => result,
                    Err(panic) => {
                        tracing::error!(?panic, "sandbox escalation requester panicked");
                        Err(crate::interaction::InteractionStatus::Cancelled)
                    }
                }
            })
        };
        let request = rx.recv().await.expect("escalation request reaches the UI");
        let crate::interaction::InteractionRequest::SandboxEscalation {
            request_id,
            command,
            origin,
            kind,
        } = request
        else {
            panic!("unexpected interaction request kind");
        };

        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::SandboxEscalationPrompt {
                request_id,
                command,
                origin,
                kind,
            },
        ));
        app.focus = Focus::Modal;
        respond_to_sandbox_escalation(&mut app, service, decision);

        let outcome = requester
            .await
            .expect("requester task")
            .expect("decision must be delivered, not cancelled");
        (app, outcome)
    }

    /// Answering a prompt hands focus back to the pane that had it when the
    /// prompt arrived, the same as dismissing it with Esc.
    #[tokio::test]
    async fn answering_a_prompt_returns_focus_to_the_calling_pane() {
        let (service, _rx) = InteractionService::new();
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.focus = Focus::Transcript;
        app.open_modal(
            ModalKind::Detail(crate::tui::event::DetailModal::SandboxEscalationPrompt {
                request_id: 7,
                command: "rm -rf target".to_string(),
                origin: None,
                kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
            }),
            crate::tui::app::ModalReturn::Caller,
        );
        respond_to_sandbox_escalation(&mut app, Arc::new(service), EscalationDecision::Deny);
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Focus::Transcript);
    }

    fn transcript_audit_banner(app: &AppState) -> Option<String> {
        app.transcript.iter().find_map(|item| match item {
            crate::tui::transcript::TranscriptItem::CommandOutput { text, .. }
                if text.contains("Sandbox escape approved") =>
            {
                Some(text.clone())
            }
            _ => None,
        })
    }

    /// The audit contract of the sandbox-escape prompt: every approval is
    /// durably recorded in the transcript with its scope and the exact
    /// command, the modal closes, and the decision reaches the waiting tool.
    #[tokio::test]
    async fn sandbox_escape_approval_audits_scope_and_delivers_decision() {
        for (decision, scope) in [
            (EscalationDecision::AllowOnce, "once"),
            (EscalationDecision::AllowForSession, "for session"),
        ] {
            let expected = std::mem::discriminant(&decision);
            let (app, outcome) = deliver_escalation_decision(decision).await;

            let banner = transcript_audit_banner(&app)
                .unwrap_or_else(|| panic!("{scope}: approval must leave an audit banner"));
            assert_eq!(
                banner,
                format!("⚠ Sandbox escape approved ({scope}): rm -rf target")
            );
            assert!(app.modal.is_none(), "{scope}: prompt must close");
            assert_eq!(app.focus, Focus::Input, "{scope}: focus returns to input");
            assert!(
                matches!(
                    outcome,
                    InteractionOutcome::SandboxEscalation(delivered)
                        if std::mem::discriminant(&delivered) == expected
                ),
                "{scope}: tool must receive the decision"
            );
        }
    }

    /// Drive one multi-select question through the real service with the given
    /// checkbox states and return the delivered answer.
    /// The first option comes ticked, as in `/bug`.
    async fn deliver_multi_select(selected: Vec<bool>) -> InteractionOutcome {
        let mut first = crate::interaction::QuestionOption::new("a", "");
        first.preselected = true;
        let (service, mut rx) = InteractionService::new();
        let service = Arc::new(service);
        let requester = {
            let service = service.clone();
            tokio::spawn(async move {
                match std::panic::AssertUnwindSafe(async {
                    service
                        .request(
                            |request_id| crate::interaction::InteractionRequest::Question {
                                request_id,
                                prompt: "pick".to_string(),
                                header: None,
                                options: vec![
                                    first,
                                    crate::interaction::QuestionOption::new("b", ""),
                                ],
                                multiple: true,
                                allow_custom: false,
                                origin: None,
                            },
                        )
                        .await
                })
                .catch_unwind()
                .await
                {
                    Ok(result) => result,
                    Err(panic) => {
                        tracing::error!(?panic, "question requester panicked");
                        Err(crate::interaction::InteractionStatus::Cancelled)
                    }
                }
            })
        };
        let request = rx.recv().await.expect("question reaches the UI");
        let crate::interaction::InteractionRequest::Question {
            request_id,
            prompt,
            header,
            options,
            multiple,
            allow_custom: _,
            origin,
        } = request
        else {
            panic!("unexpected request kind");
        };
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id,
                prompt,
                header,
                options,
                multiple,
                origin,
                cursor: 0,
                selected,
            },
        ));
        respond_to_question_submit(&mut app, service);
        requester
            .await
            .expect("requester task")
            .expect("answer must be delivered")
    }

    /// A multi-select submit is faithful: checked boxes arrive as indices and
    /// an all-deselected submit arrives as the EMPTY set — never silently
    /// substituted with the cursor row.
    #[tokio::test]
    async fn multi_select_submit_delivers_faithful_selection() {
        let outcome = deliver_multi_select(vec![false, true]).await;
        assert!(matches!(
            outcome,
            InteractionOutcome::Question(Some(crate::interaction::InteractionAnswer::Choices(
                ref picks
            ))) if picks == &vec![1]
        ));

        let outcome = deliver_multi_select(vec![false, false]).await;
        assert!(
            matches!(
                outcome,
                InteractionOutcome::Question(Some(
                    crate::interaction::InteractionAnswer::Choices(ref picks)
                )) if picks.is_empty()
            ),
            "deselecting everything must deliver an empty selection"
        );
    }

    #[tokio::test]
    async fn a_typed_answer_is_delivered_once_and_then_forgotten() {
        let (service, mut rx) = InteractionService::new();
        let service = Arc::new(service);
        let asker = service.clone();
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        let (outcome, ()) = tokio::join!(
            asker.request(
                |request_id| crate::interaction::InteractionRequest::Question {
                    request_id,
                    prompt: "Which branch?".into(),
                    header: None,
                    options: Vec::new(),
                    multiple: false,
                    allow_custom: false,
                    origin: None,
                }
            ),
            async {
                let Some(crate::interaction::InteractionRequest::Question { request_id, .. }) =
                    rx.recv().await
                else {
                    panic!("question reaches the UI");
                };
                app.open_modal(
                    ModalKind::Detail(crate::tui::event::DetailModal::QuestionPrompt {
                        reveal_cursor: false,
                        request_id,
                        prompt: "Which branch?".into(),
                        header: None,
                        options: Vec::new(),
                        multiple: false,
                        origin: None,
                        cursor: 0,
                        selected: Vec::new(),
                    }),
                    crate::tui::app::ModalReturn::Input,
                );
                app.reduce(AppAction::Modal(ModalAction::QuestionEdit(
                    crate::tui::filter::Edit::Paste(" main ".into()),
                )));
                respond_to_question_submit(&mut app, service.clone());
            }
        );
        assert!(matches!(
            outcome,
            Ok(InteractionOutcome::Question(Some(InteractionAnswer::Text(ref text))))
                if text == "main"
        ));
        assert!(app.modal.is_none());
        assert_eq!(app.modal_ui.question_answer.1.text, "");
    }

    #[tokio::test]
    async fn multi_select_enter_without_a_choice_keeps_the_question_open() {
        let (service, _rx) = InteractionService::new();
        let mut app = AppState::new("codex", "m".to_string(), ".".to_string(), None);
        app.modal = Some(ModalKind::Detail(
            crate::tui::event::DetailModal::QuestionPrompt {
                reveal_cursor: false,
                request_id: 1,
                prompt: "pick".into(),
                header: None,
                options: vec![
                    crate::interaction::QuestionOption::new("a", ""),
                    crate::interaction::QuestionOption::new("b", ""),
                ],
                multiple: true,
                origin: None,
                cursor: 0,
                selected: vec![false, false],
            },
        ));
        respond_to_question_submit(&mut app, Arc::new(service));
        assert!(app.modal.is_some(), "Enter must not send an empty answer");
    }

    /// Denials are deliberately not audited (nothing escaped), but must still
    /// close the prompt and deliver the refusal so the command aborts instead
    /// of hanging on the interaction.
    #[tokio::test]
    async fn sandbox_escape_denial_delivers_without_audit_banner() {
        let (app, outcome) = deliver_escalation_decision(EscalationDecision::Deny).await;

        assert_eq!(
            transcript_audit_banner(&app),
            None,
            "a denial must not be recorded as an approval"
        );
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Focus::Input);
        assert!(matches!(
            outcome,
            InteractionOutcome::SandboxEscalation(EscalationDecision::Deny)
        ));
    }
}
