//! The memory manager.

use super::*;

#[tokio::test]
async fn running_memory_command_opens_manager() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let home_dir = tempfile::TempDir::new().unwrap();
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
    let memory = Arc::new(crate::memory::MemoryService::load(
        home_dir.path(),
        temp_dir.path(),
        storage.clone(),
        0,
    ));
    memory
        .store()
        .write(
            crate::memory::entry::MemoryTier::User,
            crate::memory::entry::MemoryEntryType::Preference,
            None,
            "tests run with quiet",
            "Use --quiet.",
            None,
        )
        .unwrap();
    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.task_state = TaskState::Running;
    app.composer.set_text("/memory".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/memory",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(BlockingProvider)),
            memory: Some(memory),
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
    // The manager opens mid-run instead of falling to the busy-command modal.
    assert!(matches!(
        app.modal,
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { ref rows, cursor: 0 }))
            if rows.len() == 1 && rows[0].name == "tests-run-with-quiet"
    ));
}

#[tokio::test]
async fn running_memory_command_without_service_reports_status() {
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
    app.composer.set_text("/memory".to_string());
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/memory",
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
    assert!(app.modal.is_none());
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::CommandOutput {
            kind: CommandOutputKind::Status,
            text,
        } if text.contains("Memory is unavailable")
    )));
}

/// Runtime-action deps with a live memory service, for the manager/wizard
/// mutation paths that intentionally bypass the agent lock.
fn runtime_action_deps_with_memory(
    storage: &Storage,
    project_root: &std::path::Path,
    current_session_id: SessionId,
    session_store: Arc<Mutex<SessionStore>>,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
    memory: Arc<crate::memory::MemoryService>,
) -> Arc<RuntimeActionDeps> {
    let mut deps = runtime_action_deps(
        storage,
        project_root,
        current_session_id,
        session_store,
        runtime_sender,
    );
    Arc::make_mut(&mut deps).memory = Some(memory);
    deps
}

fn open_memory_manager_modal(app: &mut AppState, memory: &crate::memory::MemoryService) {
    app.modal = Some(ModalKind::Manager(
        crate::tui::event::ManagerModal::MemoryManager {
            rows: memory.store().entries(),
            cursor: 0,
        },
    ));
}

#[tokio::test]
async fn memory_manager_edit_updates_entry_in_place() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let home_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let memory = Arc::new(crate::memory::MemoryService::load(
        home_dir.path(),
        temp_dir.path(),
        storage.clone(),
        0,
    ));
    memory
        .store()
        .write(
            crate::memory::entry::MemoryTier::Project,
            crate::memory::entry::MemoryEntryType::Project,
            None,
            "tests run with quiet",
            "Use --quiet.",
            None,
        )
        .unwrap();
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current_session_id = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    open_memory_manager_modal(&mut app, &memory);

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::MemoryManagerEdit),
        &mut app,
        &mut tasks,
        runtime_action_deps_with_memory(
            &storage,
            temp_dir.path(),
            session_id,
            session_store.clone(),
            runtime_tx.clone(),
            memory.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    {
        let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
            app.modal.as_mut()
        else {
            panic!("edit should open the wizard, got {:?}", app.modal);
        };
        assert_eq!(
            state.editing,
            Some((
                crate::memory::entry::MemoryTier::Project,
                "tests-run-with-quiet".to_string()
            ))
        );
        assert_eq!(state.description, "tests run with quiet");
        // Stored bodies always end with one newline (normalize_body).
        assert_eq!(state.body.text, "Use --quiet.\n");
        // Simulate the user editing and reaching the review step.
        state.description = "tests always run quietly".to_string();
        state.body.set_text("Always pass --quiet.".to_string());
        state.step = crate::tui::memory_manager::MemoryWizardStep::Review;
    }

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::MemoryAddWizard(
            crate::tui::event::MemoryAddWizardAction::Submit,
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps_with_memory(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
            memory.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    // Back on the manager with the same (unrenamed) entry reselected.
    assert!(matches!(
        app.modal,
        Some(ModalKind::Manager(crate::tui::event::ManagerModal::MemoryManager { ref rows, cursor: 0 })) if rows.len() == 1
    ));
    let entry = memory
        .store()
        .get_exact(
            crate::memory::entry::MemoryTier::Project,
            "tests-run-with-quiet",
        )
        .expect("edited entry keeps its identity");
    assert_eq!(entry.description, "tests always run quietly");
    assert_eq!(entry.body, "Always pass --quiet.\n");
    assert!(entry.path.exists());
}

#[tokio::test]
async fn memory_manager_edit_moves_entry_across_tiers() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let home_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let memory = Arc::new(crate::memory::MemoryService::load(
        home_dir.path(),
        temp_dir.path(),
        storage.clone(),
        0,
    ));
    let written = memory
        .store()
        .write(
            crate::memory::entry::MemoryTier::Project,
            crate::memory::entry::MemoryEntryType::Project,
            None,
            "tests run with quiet",
            "Use --quiet.",
            None,
        )
        .unwrap();
    let old_path = written.entry.path.clone();
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current_session_id = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    let mut wizard = crate::tui::memory_manager::MemoryAddWizardState::for_edit(&written.entry);
    wizard.tier = crate::memory::entry::MemoryTier::User;
    wizard.step = crate::tui::memory_manager::MemoryWizardStep::Review;
    app.modal = Some(ModalKind::Wizard(
        crate::tui::event::WizardModal::MemoryAddWizard {
            state: Box::new(wizard),
        },
    ));

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::MemoryAddWizard(
            crate::tui::event::MemoryAddWizardAction::Submit,
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps_with_memory(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
            memory.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    let moved = memory
        .store()
        .get_exact(
            crate::memory::entry::MemoryTier::User,
            "tests-run-with-quiet",
        )
        .expect("entry moved to the user tier");
    assert!(moved.path.exists());
    assert!(!old_path.exists(), "old-tier file should be removed");
    assert!(
        memory
            .store()
            .get_exact(
                crate::memory::entry::MemoryTier::Project,
                "tests-run-with-quiet",
            )
            .is_none()
    );
}

#[tokio::test]
async fn memory_manager_edit_refuses_cross_tier_name_collision() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let home_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let memory = Arc::new(crate::memory::MemoryService::load(
        home_dir.path(),
        temp_dir.path(),
        storage.clone(),
        0,
    ));
    let project_entry = memory
        .store()
        .write(
            crate::memory::entry::MemoryTier::Project,
            crate::memory::entry::MemoryEntryType::Project,
            None,
            "tests run with quiet",
            "Project copy.",
            None,
        )
        .unwrap();
    memory
        .store()
        .write(
            crate::memory::entry::MemoryTier::User,
            crate::memory::entry::MemoryEntryType::Preference,
            Some("tests-run-with-quiet"),
            "tests run with quiet",
            "User copy.",
            None,
        )
        .unwrap();
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current_session_id = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    let mut wizard =
        crate::tui::memory_manager::MemoryAddWizardState::for_edit(&project_entry.entry);
    wizard.tier = crate::memory::entry::MemoryTier::User;
    wizard.step = crate::tui::memory_manager::MemoryWizardStep::Review;
    app.modal = Some(ModalKind::Wizard(
        crate::tui::event::WizardModal::MemoryAddWizard {
            state: Box::new(wizard),
        },
    ));

    let result = handle_runtime_action(
        AppAction::Modal(ModalAction::MemoryAddWizard(
            crate::tui::event::MemoryAddWizardAction::Submit,
        )),
        &mut app,
        &mut tasks,
        runtime_action_deps_with_memory(
            &storage,
            temp_dir.path(),
            session_id,
            session_store,
            runtime_tx,
            memory.clone(),
        ),
        &mut state,
    )
    .await;

    assert!(matches!(result, RuntimeActionResult::Handled));
    // The wizard stays open with an error; both tiers keep their copies.
    let Some(ModalKind::Wizard(crate::tui::event::WizardModal::MemoryAddWizard { state })) =
        app.modal.as_ref()
    else {
        panic!("collision should keep the wizard open, got {:?}", app.modal);
    };
    assert!(
        state
            .error
            .as_deref()
            .is_some_and(|error| error.contains("already exists"))
    );
    for (tier, body) in [
        (crate::memory::entry::MemoryTier::Project, "Project copy.\n"),
        (crate::memory::entry::MemoryTier::User, "User copy.\n"),
    ] {
        let entry = memory
            .store()
            .get_exact(tier, "tests-run-with-quiet")
            .expect("both copies survive");
        assert_eq!(entry.body, body);
        assert!(entry.path.exists());
    }
}
