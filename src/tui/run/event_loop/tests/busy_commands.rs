//! Commands typed while the agent works.

use super::*;

#[tokio::test]
async fn running_ctx_command_opens_modal_without_user_message() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.latest_context_report = Some(context_report());
    app.composer.set_text("/ctx".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/ctx",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.transcript.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::Context(
            _
        )))
    ));
    assert_eq!(
        app.composer.history_contents(),
        vec![crate::tui::app::ComposerContent {
            text: "/ctx".to_string(),
            chips: Vec::new()
        }]
    );
}

#[tokio::test]
async fn running_model_command_opens_picker_without_user_message() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/model".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/model",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.queue.queued_inputs.is_empty());
    assert!(
        !app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::UserMessage { text } if text == "/model"))
    );
    assert!(matches!(
        app.modal,
        Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ModelPicker { .. }
        ))
    ));
    assert!(!app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text,
        } if text.contains("queue it for after the current run")
    )));
}

#[tokio::test]
async fn running_model_selection_command_opens_queue_modal() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer
        .set_text("/model codex:openai/gpt-5.5".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/model codex:openai/gpt-5.5",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.queue.queued_inputs.is_empty());
    assert!(app.queue.deferred_commands.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand { ref input, ref rows, cursor: 0 }))
            if input == "/model codex:openai/gpt-5.5"
                && rows.first().is_some_and(|row| row.label == "Queue for next run")
    ));
}

#[tokio::test]
async fn running_compact_command_is_blocked_without_mutation() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/compact".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/compact",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.queue.queued_inputs.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand { ref input, ref rows, cursor: 0 }))
            if input == "/compact"
                && rows.iter().any(|row| row.label == "Cancel current run")
                && !rows.iter().any(|row| row.label == "Queue for next run")
    ));
    assert!(app.transcript.is_empty());
}

#[tokio::test]
async fn running_yolo_command_updates_state_without_user_message() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/yolo".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/yolo",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(yolo_mode.is_enabled());
    assert_eq!(app.modes.approval_level, crate::tool::ApprovalLevel::Yolo);
    assert!(
        !app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::UserMessage { text } if text == "/yolo"))
    );
    assert!(!app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text,
        } if text == "Autonomy set to yolo."
    )));
}

/// Audit H1: `/sandbox off` typed while the agent is busy must apply (mutate
/// the live sandbox handle and persist), not bounce into a queue modal or a
/// read-only status view.
#[tokio::test]
async fn running_sandbox_off_applies_and_persists_mid_run() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    let sandbox = crate::sandbox::CommandSandbox::disabled();
    sandbox.set_enabled(true);
    app.sandbox = Some(sandbox.clone());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/sandbox off",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(BlockingProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(
        !sandbox.is_enabled(),
        "mid-run /sandbox off must mutate the live sandbox handle"
    );
    assert_eq!(
        storage.sandbox_enabled().await.unwrap(),
        Some(false),
        "mid-run /sandbox off must persist"
    );
    assert!(
        !matches!(
            app.modal,
            Some(ModalKind::Detail(
                crate::tui::event::DetailModal::BusyCommand { .. }
            ))
        ),
        "setting toggles must not open the busy-command modal"
    );
}

/// Audit H1: `/smol on` typed mid-run persists the preference and flips the
/// app mirror immediately (the live agent syncs when the run releases the
/// agent lock).
#[tokio::test]
async fn running_smol_on_applies_preference_mid_run() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/smol on",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(BlockingProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert_eq!(
        app.modes.work_modes.active(),
        crate::work_mode::WorkMode::Smol,
        "mid-run /smol on must flip the app mirror immediately"
    );
    assert_eq!(
        storage.work_mode().await.unwrap(),
        crate::work_mode::WorkMode::Smol,
        "mid-run /smol on must persist the preference"
    );
    assert!(
        !matches!(
            app.modal,
            Some(ModalKind::Detail(
                crate::tui::event::DetailModal::BusyCommand { .. }
            ))
        ),
        "setting toggles must not open the busy-command modal"
    );
    assert!(app.transcript.is_empty());
    assert!(
        app.notices
            .session_toast
            .as_ref()
            .is_some_and(|toast| toast.text.starts_with("SMOL mode on."))
    );
}

/// The busy-command modal's "Open read-only view" action routes through the
/// same executor as the running composer path, so e.g. `/sandbox status`
/// opens the same SandboxStatus modal on both surfaces (audit H1: the old
/// duplicate busy executor had drifted).
#[tokio::test]
async fn busy_modal_read_only_executor_matches_running_path() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.sandbox = Some(crate::sandbox::CommandSandbox::disabled());

    crate::tui::run::commands::apply_non_idle_read_only_command(
        "/sandbox status",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(BlockingProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &mut state,
    )
    .await;

    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Manager(
                crate::tui::event::ManagerModal::SandboxStatus { .. }
            ))
        ),
        "/sandbox status through the shared read-only executor must open the SandboxStatus modal"
    );
}

/// `/skills` and `/agents` must open while a run holds the agent lock — the
/// lock is held for a turn's entire duration, and the old lock-taking open
/// path froze the whole event loop until the turn finished. Rows now build
/// from the app's shared handles + mirrors, never the agent lock.
#[tokio::test]
async fn skills_and_agents_modals_open_while_agent_lock_is_held() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut app = app();
    app.task_state = TaskState::Running;

    let agent = test_agent(Box::new(BlockingProvider));
    // Simulate a running turn: the run task holds the guard until it finishes.
    let _running_turn_guard = agent.lock().await;

    for (input, expect_skill_manager) in [("/skills", true), ("/agents", false)] {
        app.modal = None;
        let mut state = PersistenceCommandState {
            current_session_id: &mut current_session_id,
            signatures: &mut signatures,
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            crate::tui::run::commands::apply_non_idle_read_only_command(
                input,
                &mut app,
                PersistenceCommandDeps {
                    storage: &storage,
                    agent: agent.clone(),
                    memory: None,
                    session_store: Arc::new(Mutex::new(authorized_codex_store())),
                    registry: Arc::new(ProviderRegistry::default_registry()),
                    model_catalog: test_model_catalog(),
                    todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
                    plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
                    project_root: temp_dir.path(),
                    active_session_id: Arc::new(Mutex::new(Some(current_id))),
                },
                &mut state,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{input} must not await the held agent lock"));
        if expect_skill_manager {
            assert!(
                matches!(
                    app.modal,
                    Some(ModalKind::Manager(
                        crate::tui::event::ManagerModal::SkillManager { .. }
                    ))
                ),
                "/skills must open its manager mid-run"
            );
        } else {
            assert!(
                matches!(
                    app.modal,
                    Some(ModalKind::Manager(
                        crate::tui::event::ManagerModal::AgentBrowser { .. }
                    ))
                ),
                "/agents must open its browser mid-run"
            );
        }
    }
}

/// Editing or toggling a built-in subagent from the `/agents` browser must not
/// take the agent lock: the browser opens mid-run, and a running turn holds
/// that lock for its whole duration. Both actions read the shared
/// `app.resources.builtin_subagents` handle instead, so they complete with the lock held —
/// the old lock-taking path froze the TUI until the turn finished.
#[tokio::test]
async fn agent_browser_edit_and_toggle_do_not_block_on_held_agent_lock() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());

    let agent = test_agent(Box::new(BlockingProvider));
    // Simulate a running turn: the run task holds the guard until it finishes.
    let _running_turn_guard = agent.lock().await;

    // A built-in row is selected in the browser; its settings live in the shared
    // handle the app cloned at startup, not behind the agent lock.
    let rows = crate::tui::agent_composer::browser_rows_with_settings(
        &crate::resource::agent::AgentRegistry::empty(),
        &std::collections::BTreeMap::new(),
    );
    let builtin_id = rows[0].builtin_id.expect("first row is a built-in");

    let mut app = app();
    app.task_state = TaskState::Running;
    app.resources.builtin_subagents = crate::subagent::SharedBuiltinSubagentSettings::default();
    app.modal = Some(ModalKind::Manager(
        crate::tui::event::ManagerModal::AgentBrowser {
            rows: rows.clone(),
            cursor: 0,
        },
    ));

    // Fresh deps per dispatch (each is consumed by value); all borrow the same
    // held-lock agent so a stray `agent.lock().await` would deadlock the test.
    let make_deps = || {
        let (interaction, _interaction_rx) = InteractionService::new();
        Arc::new(RuntimeActionDeps {
            interaction: Arc::new(interaction),
            runtime_sender: runtime_tx.clone(),
            agent: agent.clone(),
            memory: None,
            yolo_mode: crate::yolo::YoloMode::new(),
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            permissions: crate::permissions::PermissionManager::memory_only(),
            domain_permissions: crate::permissions::PermissionManager::memory_only_domains(),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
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
        })
    };

    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };

    // Toggle the built-in's enabled flag while the lock is held.
    tokio::time::timeout(
        Duration::from_secs(5),
        handle_runtime_action(
            AppAction::Effect(EffectAction::AgentBrowserToggleEnabled),
            &mut app,
            &mut tasks,
            make_deps(),
            &mut state,
        ),
    )
    .await
    .expect("toggling a built-in must not await the held agent lock");
    assert!(
        !app.resources
            .builtin_subagents
            .get(builtin_id)
            .unwrap()
            .enabled,
        "toggle must flip the built-in in the shared handle, off the agent lock"
    );
    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Manager(
                crate::tui::event::ManagerModal::AgentBrowser { .. }
            ))
        ),
        "toggle must reopen the browser"
    );

    // Open the composer to edit the built-in while the lock is still held.
    tokio::time::timeout(
        Duration::from_secs(5),
        handle_runtime_action(
            AppAction::Effect(EffectAction::AgentBrowserEdit),
            &mut app,
            &mut tasks,
            make_deps(),
            &mut state,
        ),
    )
    .await
    .expect("editing a built-in must not await the held agent lock");
    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Wizard(
                crate::tui::event::WizardModal::AgentComposer { .. }
            ))
        ),
        "edit must open the composer mid-run"
    );

    let expected_settings = {
        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::AgentComposer { state })) =
            &mut app.modal
        else {
            panic!("built-in composer must remain open");
        };
        state.model.set_text("codex:gpt-5-live".to_string());
        state.effort_index = 4;
        state
            .fallback_model
            .set_text("anthropic:claude-live".to_string());
        state.fallback_effort_index = 2;
        state.step = crate::tui::agent_composer::AgentComposerStep::Review;
        state.builtin_subagent_settings().unwrap().1
    };
    tokio::time::timeout(
        Duration::from_secs(5),
        handle_runtime_action(
            AppAction::Picker(PickerAction::AgentComposer(
                crate::tui::event::AgentComposerAction::Submit,
            )),
            &mut app,
            &mut tasks,
            make_deps(),
            &mut state,
        ),
    )
    .await
    .expect("saving built-in settings must not await the held agent lock");
    assert_eq!(
        app.resources.builtin_subagents.get(builtin_id).as_ref(),
        Some(&expected_settings),
        "successful persistence must publish the settings to later launches"
    );
    assert_eq!(
        storage
            .load_builtin_subagent_settings()
            .await
            .unwrap()
            .get(&builtin_id),
        Some(&expected_settings),
        "built-in settings must reach storage before publication"
    );

    let mut custom = crate::tui::agent_composer::AgentComposerState::new();
    custom.name.set_text("live custom".to_string());
    custom
        .description
        .set_text("saved during an active run".to_string());
    custom
        .prompt
        .set_text("Inspect the requested files.".to_string());
    custom.step = crate::tui::agent_composer::AgentComposerStep::Review;
    let custom_path =
        crate::tui::agent_composer::agent_file_path(&custom, storage.home_dir(), temp_dir.path());
    app.modal = Some(ModalKind::Wizard(
        crate::tui::event::WizardModal::AgentComposer {
            state: Box::new(custom),
        },
    ));
    tokio::time::timeout(
        Duration::from_secs(5),
        handle_runtime_action(
            AppAction::Picker(PickerAction::AgentComposer(
                crate::tui::event::AgentComposerAction::Submit,
            )),
            &mut app,
            &mut tasks,
            make_deps(),
            &mut state,
        ),
    )
    .await
    .expect("saving a custom agent must not await the held agent lock");
    let custom_markdown = std::fs::read_to_string(&custom_path).unwrap();
    assert!(custom_markdown.contains("name: \"live custom\""));
    assert!(custom_markdown.contains("Inspect the requested files."));
}

#[tokio::test]
async fn running_commit_command_is_blocked_without_user_message() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/commit".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/commit",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.queue.queued_inputs.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand { ref input, ref rows, cursor: 0 }))
            if input == "/commit"
                && rows.iter().any(|row| row.label == "Cancel current run")
                && !rows.iter().any(|row| row.label == "Queue for next run")
    ));
    assert!(
        !app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::UserMessage { text } if text == "/commit"))
    );
}

#[tokio::test]
async fn running_pr_command_is_blocked_without_user_message() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/pr".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/pr",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(authorized_codex_store())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_id))),
        },
        &yolo_mode,
        &mut state,
    )
    .await;

    assert!(handled);
    assert!(app.input().is_empty());
    assert!(app.queue.queued_inputs.is_empty());
    assert!(matches!(
        app.modal,
        Some(ModalKind::Detail(crate::tui::event::DetailModal::BusyCommand { ref input, ref rows, cursor: 0 }))
            if input == "/pr"
                && rows.iter().any(|row| row.label == "Cancel current run")
                && !rows.iter().any(|row| row.label == "Queue for next run")
    ));
    assert!(
        !app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::UserMessage { text } if text == "/pr"))
    );
}

/// The real submit path must keep registry-backed manager views available while
/// a running turn owns the agent mutex.
#[tokio::test]
async fn registered_submit_views_open_while_the_agent_lock_is_held() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let agent = test_agent(Box::new(BlockingProvider));
    let _running_turn_guard = agent.lock().await;
    let subagents = crate::subagent::SubagentRegistry::new();
    let peer_bus = crate::peer::PeerBus::new(
        storage.clone(),
        Arc::new(Mutex::new(Some(current_id))),
        temp_dir.path().to_path_buf(),
    );
    let update_config = crate::config::UpdateConfig::default();
    let goal = crate::goal::GoalService::default();
    let mut app = app();
    app.task_state = TaskState::Running;

    for input in ["/skills", "/agents", "/tasks", "/subtasks"] {
        app.modal = None;
        let mut deps = runtime_action_deps(
            &storage,
            temp_dir.path(),
            current_id,
            Arc::new(Mutex::new(authorized_codex_store())),
            runtime_tx.clone(),
        );
        Arc::make_mut(&mut deps).agent = agent.clone();
        let mut state = PersistenceCommandState {
            current_session_id: &mut current_session_id,
            signatures: &mut signatures,
        };
        let handled = tokio::time::timeout(
            Duration::from_secs(5),
            handle_toplevel_submit_command(
                input,
                &mut app,
                &mut tasks,
                deps,
                &mut state,
                ToplevelCommandCtx {
                    subagents: &subagents,
                    peer_bus: &peer_bus,
                    update_config: &update_config,
                    goal: &goal,
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{input} must not await the held agent lock"));
        assert!(handled);
        let Some(ModalKind::Manager(modal)) = &app.modal else {
            panic!("{input} did not open a manager view");
        };
        use crate::tui::event::ManagerModal;
        assert!(
            match input {
                "/skills" => matches!(modal, ManagerModal::SkillManager { .. }),
                "/agents" => matches!(modal, ManagerModal::AgentBrowser { .. }),
                "/tasks" => matches!(modal, ManagerModal::TaskList { .. }),
                "/subtasks" => matches!(modal, ManagerModal::SubtaskList { .. }),
                _ => false,
            },
            "{input} opened the wrong manager view"
        );
        assert_eq!(app.task_state, TaskState::Running);
        assert!(!tasks.is_busy(), "{input} must not start a command task");
    }
}

/// Exercise the registered handler, including init usage fallback, without a
/// provider call or an agent mutex acquisition.
#[tokio::test]
async fn registered_idle_local_handlers_dispatch_the_selected_modal_and_usage() {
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
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let agent = test_agent(Box::new(BlockingProvider));
    let _agent_guard = agent.lock().await;
    let mut app = app();
    for input in ["/agents new", "/mode", "/initfoo"] {
        app.modal = None;
        let selected = idle_slash_command(input).unwrap();
        assert!(!selected.dispatches_model_work());
        let mut deps = runtime_action_deps(
            &storage,
            temp_dir.path(),
            current_id,
            Arc::new(Mutex::new(authorized_codex_store())),
            runtime_tx.clone(),
        );
        Arc::make_mut(&mut deps).agent = agent.clone();
        let mut state = PersistenceCommandState {
            current_session_id: &mut current_session_id,
            signatures: &mut signatures,
        };
        tokio::time::timeout(
            Duration::from_secs(5),
            handle_idle_slash_command(selected, input, &mut app, &mut tasks, deps, &mut state),
        )
        .await
        .unwrap_or_else(|_| panic!("{input} must not acquire the held agent lock"));
        match input {
            "/agents new" => assert!(matches!(
                app.modal,
                Some(ModalKind::Wizard(
                    crate::tui::event::WizardModal::AgentComposer { .. }
                ))
            )),
            "/mode" => assert!(matches!(
                app.modal,
                Some(ModalKind::Picker(
                    crate::tui::event::PickerModal::ModePicker { .. }
                ))
            )),
            _ => assert!(app.transcript.iter().any(|item| matches!(item,
                TranscriptItem::CommandOutput { kind: CommandOutputKind::Error, text, .. }
                    if text == "Usage: /init"))),
        }
        assert!(!tasks.is_busy(), "{input} must not start model work");
        assert_eq!(app.task_state, TaskState::Idle);
    }
}
