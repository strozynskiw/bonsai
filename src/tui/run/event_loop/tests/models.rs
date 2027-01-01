//! Providers, authorization and choosing a model.

use super::*;

#[test]
fn keyring_recovery_notice_only_names_unresolved_unauthorized_providers() {
    let registry = ProviderRegistry::default_registry();
    let mut sessions = SessionStore::default();
    sessions.ensure_provider("anthropic");
    sessions.session_mut("anthropic").credential_source = crate::session::CredentialSource::Keyring;
    let notice = keyring_recovery_notice(&registry, &sessions).expect("missing recovery notice");
    assert!(notice.contains("anthropic"));
    assert!(notice.contains("Unlock"));
    assert!(notice.contains("retained"));
    sessions.session_mut("anthropic").api_key = "synthetic-secret".into();
    assert!(keyring_recovery_notice(&registry, &sessions).is_none());
}

#[test]
fn provider_snapshot_tracks_active_authorization_when_another_provider_is_authorized() {
    let catalog = test_model_catalog();
    let registry = Arc::new(ProviderRegistry::from_catalog(&catalog));
    let mut session = SessionStore::default();
    session.ensure_provider("anthropic");
    session.session_mut("anthropic").api_key = "synthetic-key".into();
    session.ensure_provider("openai-compatible");
    let active = session.session_mut("openai-compatible");
    active.model = "mock-model".into();
    active.base_url.clear();
    session.set_current_kind_id("openai-compatible");
    let store = Arc::new(Mutex::new(session));
    let mut app = AppState::new("openai-compatible", "mock-model".into(), ".".into(), None);
    let mut signature = None;

    assert!(refresh_cached_model_choices(
        &mut app,
        &store,
        &registry,
        &catalog,
        &mut signature
    ));
    assert!(app.choices.has_authorized_provider);
    assert!(app.active_provider_needs_authorization());

    store
        .try_lock()
        .unwrap()
        .session_mut("openai-compatible")
        .base_url = "http://127.0.0.1:9/v1".into();
    assert!(refresh_cached_model_choices(
        &mut app,
        &store,
        &registry,
        &catalog,
        &mut signature
    ));
    assert!(!app.active_provider_needs_authorization());

    store
        .try_lock()
        .unwrap()
        .session_mut("openai-compatible")
        .base_url
        .clear();
    assert!(refresh_cached_model_choices(
        &mut app,
        &store,
        &registry,
        &catalog,
        &mut signature
    ));
    assert!(app.active_provider_needs_authorization());
}

struct ModelListingCodexFactory {
    list_models_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ProviderFactory for ModelListingCodexFactory {
    fn metadata(&self) -> &ProviderMetadata {
        crate::provider::metadata_for("codex").unwrap()
    }

    async fn authorize(&self, _input: AuthInput) -> anyhow::Result<AuthorizeOutcome> {
        Ok(AuthorizeOutcome::default())
    }

    fn is_authorized(&self, session: &crate::session::ProviderSession) -> bool {
        !session.api_key.trim().is_empty() && !session.account_id.trim().is_empty()
    }

    fn clear_authorization(&self, session: &mut crate::session::ProviderSession) {
        session.api_key.clear();
        session.account_id.clear();
    }

    async fn list_available_models(
        &self,
        _session: &crate::session::ProviderSession,
    ) -> anyhow::Result<crate::model_catalog::LiveModelAvailability> {
        self.list_models_calls.fetch_add(1, Ordering::SeqCst);
        Ok(
            crate::model_catalog::LiveModelAvailability::from_remote_ids(vec![
                "gpt-new".to_string(),
            ]),
        )
    }
}

#[tokio::test]
async fn cached_model_picker_opens_without_command_task() {
    let registry = Arc::new(ProviderRegistry::default_registry());
    let store = authorized_codex_store();
    let session_store = Arc::new(Mutex::new(store));
    let mut app = app();

    open_cached_model_picker(&mut app, session_store, registry, test_model_catalog()).await;

    assert_eq!(app.task_state, TaskState::Idle);
    assert!(app.transcript.is_empty());
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { entries, .. })) =
        &app.modal
    else {
        panic!("model picker should be open");
    };
    assert!(entries.iter().any(|entry| {
        entry.provider_id == "codex" && entry.provider_label == "Codex" && entry.model == "gpt-5.5"
    }));
}

#[tokio::test]
async fn cached_model_picker_does_not_refresh_provider_models() {
    let list_models_calls = Arc::new(AtomicUsize::new(0));
    let registry = Arc::new(ProviderRegistry::new(vec![Arc::new(
        ModelListingCodexFactory {
            list_models_calls: list_models_calls.clone(),
        },
    )]));
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    let mut app = app();

    open_cached_model_picker(
        &mut app,
        session_store,
        registry,
        Arc::new(crate::model_catalog::ModelCatalog::load_builtin().unwrap()),
    )
    .await;

    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { entries, .. })) =
        &app.modal
    else {
        panic!("model picker should be open");
    };
    assert!(entries.iter().all(|entry| entry.model != "gpt-new"));
    assert_eq!(list_models_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn model_picker_shortcut_key_persists_and_toggles_selection() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut saved_store = authorized_codex_store();
    saved_store.set_current_kind_id("codex");
    storage
        .save_session_store_with_auth_policy(
            &saved_store,
            crate::session::SaveAuthPolicy::PreserveExisting,
        )
        .await
        .unwrap();
    let mut loaded_store = SessionStore::load_with_storage(&storage).await.unwrap();
    // Credentials no longer round-trip through SQLite. This test exercises
    // model-shortcut persistence, so inject the runtime Codex authorization
    // after loading the persistence-backed store.
    loaded_store.session_mut("codex").api_key = "codex-token".to_string();
    loaded_store.session_mut("codex").account_id = "codex-account".to_string();
    let session_store = Arc::new(Mutex::new(loaded_store));
    let registry = Arc::new(ProviderRegistry::default_registry());
    let model_catalog = test_model_catalog();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current_session_id = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();

    open_cached_model_picker(&mut app, session_store.clone(), registry, model_catalog).await;
    app.picker_state_mut().unwrap().active_pane = ModelPickerPane::Reasoning;
    let selected_model = {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
            entries, ..
        })) = &app.modal
        else {
            panic!("model picker should be open");
        };
        app.picker_state()
            .selected_model(entries)
            .expect("model picker should select a model")
            .model
            .clone()
    };
    let key = crate::model_role::ModelShortcutKey::new('z').unwrap();

    let assigned = handle_runtime_action(
        AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::AssignShortcut(key),
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(assigned, RuntimeActionResult::Handled));
    {
        let session = session_store.lock().await;
        let binding = session
            .model_shortcut_binding(key)
            .expect("shortcut key should persist selected model");
        assert_eq!(binding.provider_id.as_str(), "codex");
        assert_eq!(binding.model, selected_model);
    }
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { entries, .. })) =
        &app.modal
    else {
        panic!("model picker should stay open");
    };
    let entry = app
        .picker_state()
        .selected_model(entries)
        .expect("model picker should keep a selected model");
    assert!(
        entry
            .shortcut_bindings
            .iter()
            .any(|(bound, _)| *bound == key)
    );

    let toggled = handle_runtime_action(
        AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::AssignShortcut(key),
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx,
        ),
        &mut state,
    )
    .await;

    assert!(matches!(toggled, RuntimeActionResult::Handled));
    assert!(
        session_store
            .lock()
            .await
            .model_shortcut_binding(key)
            .is_none()
    );
    let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker { entries, .. })) =
        &app.modal
    else {
        panic!("model picker should stay open");
    };
    let entry = app
        .picker_state()
        .selected_model(entries)
        .expect("model picker should keep a selected model");
    assert!(
        entry
            .shortcut_bindings
            .iter()
            .all(|(bound, _)| *bound != key)
    );
}

#[tokio::test]
async fn model_picker_submit_while_running_queues_selected_model() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let current_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "gpt-5",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let registry = Arc::new(ProviderRegistry::default_registry());
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    let model_catalog = test_model_catalog();
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    open_cached_model_picker(
        &mut app,
        session_store.clone(),
        registry.clone(),
        model_catalog.clone(),
    )
    .await;
    let selected_reasoning = {
        let Some(ModalKind::Picker(crate::tui::event::PickerModal::ModelPicker {
            entries, ..
        })) = &app.modal
        else {
            panic!("model picker should be open");
        };
        let entry = app
            .picker_state()
            .selected_model(entries)
            .expect("model picker should select a model");
        let choices = AppState::model_picker_reasoning_choices(entry);
        let reasoning = choices
            .iter()
            .copied()
            .find(|candidate| *candidate != ReasoningSelection::default())
            .expect("selected model should expose a non-default reasoning option");
        app.picker_state_mut().unwrap().reasoning_cursor = choices
            .iter()
            .position(|candidate| *candidate == reasoning)
            .unwrap_or(0);
        reasoning
    };
    let (interaction, _interaction_rx) = InteractionService::new();

    let result = handle_runtime_action(
        AppAction::Picker(PickerAction::ModelPicker(
            crate::tui::event::ModelPickerAction::Submit,
        )),
        &mut app,
        &mut tasks,
        Arc::new(RuntimeActionDeps {
            interaction: Arc::new(interaction),
            runtime_sender: runtime_tx,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            yolo_mode: crate::yolo::YoloMode::new(),
            session_store,
            permissions: crate::permissions::PermissionManager::memory_only(),
            domain_permissions: crate::permissions::PermissionManager::memory_only_domains(),
            registry,
            model_catalog,
            storage: (storage).clone(),
            project_root: (temp_dir.path()).to_path_buf(),
            session_project_root: (temp_dir.path()).to_path_buf(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            sink: Arc::new(NullSink),
            background_tasks: Arc::new(BackgroundTaskRegistry::new()),
            terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
            peer_bus: None,
        }),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    assert!(app.modal.is_none());
    assert!(app.queue.queued_inputs.is_empty());
    assert!(matches!(
        app.queue.deferred_commands.as_slice(),
        [DeferredCommand {
            input,
            label,
            payload: DeferredCommandPayload::ModelSelection(selection),
            ..
        }]
            if input.starts_with("/model ")
                && label == input
                && selection.reasoning == selected_reasoning
    ));
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text,
        }) if text.starts_with("Queued /model ")
    ));
}

#[tokio::test]
async fn model_picker_selection_preserves_agent_context() {
    use crate::storage::SessionKind;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let mut store = SessionStore::default();
    store.ensure_provider("codex");
    store.ensure_provider("anthropic");
    store.session_mut("codex").api_key = "codex-token".to_string();
    store.session_mut("codex").account_id = "codex-account".to_string();
    store.session_mut("anthropic").api_key = "anthropic-token".to_string();
    store.set_current_kind_id("codex");
    storage
        .save_session_store_with_auth_policy(
            &store,
            crate::session::SaveAuthPolicy::PreserveExisting,
        )
        .await
        .unwrap();
    let session_store = Arc::new(Mutex::new(
        SessionStore::load_with_storage(&storage).await.unwrap(),
    ));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::new(ProviderRegistry::new(vec![
        Arc::new(RecordingProviderFactory::new("codex", requests.clone())),
        Arc::new(RecordingProviderFactory::new("anthropic", requests.clone())),
    ]));
    let catalog = test_model_catalog();
    let original = session_store.lock().await.clone();
    let target = crate::model_resolution::run_target_for_current_model_with_catalog(
        &registry,
        &original,
        Some(&catalog),
    );
    let agent = test_agent(
        registry
            .lookup("codex")
            .unwrap()
            .build_target(original.current_session(), &target),
    );
    {
        let mut guard = agent.lock().await;
        guard
            .restore_text_history(&[
                (
                    "user".to_string(),
                    "keep this model switch context".to_string(),
                ),
                ("assistant".to_string(), "still here".to_string()),
            ])
            .await
            .unwrap();
    }
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let mut app = app();
    let id = storage
        .start_lifecycle_session(
            temp_dir.path(),
            original.current_kind_id(),
            &original.current_session().model,
            original.current_session().reasoning,
        )
        .await
        .unwrap();
    app.set_session_identity(id, "workspace", "");

    let select = |state: &mut AppState| {
        switch_model_selection(
            ModelSelection {
                provider_id: "anthropic".to_string(),
                connection_id: "anthropic".to_string(),
                model_id: Some("anthropic/claude-sonnet-4-5".to_string()),
                model: "claude-sonnet-4-5".to_string(),
                selection_input: Some("anthropic:claude-sonnet-4-5".to_string()),
                reasoning: crate::provider::ReasoningSelection::default(),
                size: Default::default(),
            },
            state,
            agent.clone(),
            session_store.clone(),
            registry.clone(),
            catalog.clone(),
            sender.clone(),
        )
    };

    crate::tui::task::fail_model_save(&storage).await;
    select(&mut app);
    let error = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    app.reduce(AppAction::Core(CoreAction::Runtime(error)));
    assert_eq!(app.task_state, TaskState::Idle);
    assert_eq!(
        storage.session_kind(id).await.unwrap(),
        SessionKind::LifecycleOnly
    );
    assert!(app.transcript.iter().any(|item| matches!(item, TranscriptItem::CommandOutput{kind:CommandOutputKind::Error,text} if text.contains("binding failure"))));
    for current in [
        session_store.lock().await.clone(),
        SessionStore::load_with_storage(&storage).await.unwrap(),
    ] {
        assert_eq!(
            current.current_model_selection_input(),
            original.current_model_selection_input()
        );
    }
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query("DROP TRIGGER reject_binding")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let send = || async {
        Box::pin(agent.lock().await.run(
            "check installed provider",
            tokio_util::sync::CancellationToken::new(),
            Arc::new(NullSink),
        ))
        .await
        .unwrap();
    };
    send().await;
    assert_eq!(requests.lock().await[0].provider_id, "codex");
    select(&mut app);
    let committed = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(committed, RuntimeEvent::Run(RunEvent::ModelCommitted { session_id, .. }) if session_id == id)
    );
    assert_eq!(
        storage.session_kind(id).await.unwrap(),
        SessionKind::ProviderProbe
    );
    app.reduce(AppAction::Core(CoreAction::Runtime(committed)));
    let event = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
        .await
        .unwrap()
        .expect("model switch should send a runtime event");
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));

    assert_eq!(app.task_state, TaskState::Idle);
    assert_eq!(app.provider, "anthropic");
    assert_eq!(app.model, "anthropic/claude-sonnet-4-5");
    assert!(!app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text,
        } if text.starts_with("Model set to ")
    )));
    send().await;
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].provider_id, "anthropic");
    drop(requests);
    assert_eq!(
        SessionStore::load_with_storage(&storage)
            .await
            .unwrap()
            .current_kind_id(),
        "anthropic"
    );
    let context_report = agent.lock().await.context_report();
    assert!(
        context_report
            .entries
            .iter()
            .any(|entry| { entry.text.contains("keep this model switch context") })
    );
    assert!(app.latest_context_report.is_some());
}

#[tokio::test]
async fn command_provider_selection_persists_active_session_model() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "old-model",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let mut app = app();
    let event = RuntimeEvent::Command(CommandEvent::Finished(Box::new(
        CommandOutcomeEvent::Applied {
            generation: None,
            clear_transcript: false,
            messages: Vec::new(),
            provider: Some(Box::new(ProviderRunSelection {
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                reasoning: ReasoningSelection::High,
            })),
            context_report: None,
            quit: false,
            open_modal: None,
        },
    )));

    let selection = provider_selection_to_persist(&app, &event);
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));
    persist_provider_selection(&storage, session_id, selection).await;

    let summary = storage.session_summary(session_id).await.unwrap().unwrap();
    assert_eq!(summary.provider_id, "anthropic");
    assert_eq!(summary.model, "claude-sonnet-4-5");
    assert_eq!(summary.reasoning, ReasoningSelection::High);
}

#[tokio::test]
async fn stale_provider_selection_does_not_persist_active_session_model() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "old-model",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let mut app = app();
    let stale_generation = app.command_generation().wrapping_add(1);
    let event = RuntimeEvent::Command(CommandEvent::Finished(Box::new(
        CommandOutcomeEvent::Applied {
            generation: Some(stale_generation),
            clear_transcript: false,
            messages: Vec::new(),
            provider: Some(Box::new(ProviderRunSelection {
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-5".to_string(),
                reasoning: ReasoningSelection::High,
            })),
            context_report: None,
            quit: false,
            open_modal: None,
        },
    )));

    let selection = provider_selection_to_persist(&app, &event);
    app.reduce(AppAction::Core(CoreAction::Runtime(event)));
    persist_provider_selection(&storage, session_id, selection).await;

    let summary = storage.session_summary(session_id).await.unwrap().unwrap();
    assert_eq!(summary.provider_id, "codex");
    assert_eq!(summary.model, "old-model");
    assert_eq!(summary.reasoning, ReasoningSelection::default());
}

#[tokio::test]
async fn authorize_command_task_opens_provider_picker() {
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let registry = Arc::new(ProviderRegistry::default_registry());
    let mut session = SessionStore::default();
    for factory in registry.all() {
        session.ensure_provider(&factory.metadata().id);
    }
    let session_store = Arc::new(Mutex::new(session));
    let temp_dir = tempfile::TempDir::new().expect("temp dir should be created");

    tasks
        .start_command(
            "/authorize".to_string(),
            0,
            CommandTaskDeps {
                agent: test_agent(Box::new(CompleteProvider)),
                session_store,
                project_root: temp_dir.path().to_path_buf(),
                registry,
                model_catalog: Arc::new(
                    crate::model_catalog::ModelCatalog::load_builtin().unwrap(),
                ),
                storage: None,
                credential_persistence: crate::session::CredentialPersistence::File,
                active_mode: Some(crate::agent::AgentMode::Coding),
            },
        )
        .expect("command should start");

    let event = tokio::time::timeout(Duration::from_secs(1), runtime_rx.recv())
        .await
        .expect("command should produce an event")
        .expect("runtime event should be present");
    let RuntimeEvent::Command(CommandEvent::Finished(event)) = event else {
        panic!("expected authorize provider picker event");
    };
    let CommandOutcomeEvent::Applied {
        open_modal:
            Some(ModalKind::Picker(crate::tui::event::PickerModal::AuthorizeProviderPicker {
                providers,
                cursor: 0,
                ..
            })),
        ..
    } = *event
    else {
        panic!("expected authorize provider picker event");
    };
    assert!(
        providers
            .iter()
            .any(|provider| provider.provider_id == "codex")
    );
}

#[tokio::test]
async fn authorize_command_task_opens_key_prompt_without_status_message() {
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let registry = Arc::new(ProviderRegistry::default_registry());
    let mut session = SessionStore::default();
    for factory in registry.all() {
        session.ensure_provider(&factory.metadata().id);
    }
    let session_store = Arc::new(Mutex::new(session));
    let temp_dir = tempfile::TempDir::new().expect("temp dir should be created");

    tasks
        .start_command(
            "/authorize opencode".to_string(),
            0,
            CommandTaskDeps {
                agent: test_agent(Box::new(CompleteProvider)),
                session_store,
                project_root: temp_dir.path().to_path_buf(),
                registry,
                model_catalog: Arc::new(
                    crate::model_catalog::ModelCatalog::load_builtin().unwrap(),
                ),
                storage: None,
                credential_persistence: crate::session::CredentialPersistence::File,
                active_mode: Some(crate::agent::AgentMode::Coding),
            },
        )
        .expect("command should start");

    let event = tokio::time::timeout(Duration::from_secs(1), runtime_rx.recv())
        .await
        .expect("command should produce an event")
        .expect("runtime event should be present");
    let RuntimeEvent::Command(CommandEvent::Finished(event)) = event else {
        panic!("expected authorize key prompt event");
    };
    let CommandOutcomeEvent::Applied {
        messages,
        open_modal:
            Some(ModalKind::Detail(crate::tui::event::DetailModal::ApiKeyPrompt {
                provider_id,
                form: initial_form,
            })),
        ..
    } = *event
    else {
        panic!("expected authorize key prompt event");
    };
    assert_eq!(provider_id, "opencode");
    assert!(initial_form.origins.is_empty());
    assert!(messages.is_empty());
}

#[tokio::test]
async fn apply_persona_model_switches_to_the_modes_recorded_entry() {
    let agent = test_agent(Box::new(CompleteProvider));
    let mut store = authorized_codex_store();
    // Planning has its own recorded model on another provider; the session is
    // currently on opencode.
    store
        .mode_models
        .insert("planning".to_string(), "codex:gpt-5.5".to_string());
    let deps = crate::tui::task::PersonaModelDeps {
        agent: agent.clone(),
        session_store: Arc::new(Mutex::new(store)),
        registry: Arc::new(ProviderRegistry::default_registry()),
        model_catalog: test_model_catalog(),
        custom_agents: crate::resource::agent::shared_registry(
            crate::resource::agent::AgentRegistry::empty(),
        ),
    };

    // Modes without an entry (Coding here) and Review keep the current model.
    let coding = crate::agent::ActivePersona::Builtin(AgentMode::Coding);
    assert!(
        crate::tui::task::apply_persona_model(&deps, &coding, None)
            .await
            .is_none(),
        "no recorded entry should keep the current model"
    );
    let review = crate::agent::ActivePersona::Builtin(AgentMode::Review);
    assert!(
        crate::tui::task::apply_persona_model(&deps, &review, None)
            .await
            .is_none(),
        "review follows the current model"
    );

    // Planning applies its entry: session + agent switch to codex/gpt-5.5.
    let planning = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
    let selection = crate::tui::task::apply_persona_model(&deps, &planning, None)
        .await
        .expect("planning's recorded model should apply");
    // The session persists the canonical model id the catalog resolves.
    assert_eq!(selection.model, "openai/gpt-5.5");
    {
        let session = deps.session_store.lock().await;
        assert_eq!(session.current_kind_id(), "codex");
        assert_eq!(session.current_session().model, "openai/gpt-5.5");
    }

    // Idempotent: a second apply for the same persona is a no-op.
    assert!(
        crate::tui::task::apply_persona_model(&deps, &planning, None)
            .await
            .is_none(),
        "an already-current model should not reapply"
    );
}

#[tokio::test]
async fn sync_agent_mode_and_refresh_applies_selection_after_run_ends() {
    // Regression (session 7): a persona selected mid-run — e.g. the findings
    // auto-open flipping Review → Planning — must never cancel the run; it is
    // applied by the post-completion sync once the run ends.
    let mut app = app();
    let agent = agent_with_distinct_registries();

    // Mid-run: selection changes, but the busy guard leaves the agent alone.
    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    app.view = View::Plan;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
    sync_agent_mode_and_refresh(&mut app, agent.clone()).await;

    // Run finished (completed or interrupted): the selection lands.
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));
    sync_agent_mode_and_refresh(&mut app, agent.clone()).await;
    assert_eq!(
        agent.lock().await.active_persona(),
        &crate::agent::ActivePersona::Builtin(AgentMode::Planning),
        "selection made mid-run should apply once the run ends"
    );
}
