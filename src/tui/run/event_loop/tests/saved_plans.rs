//! Saving, opening and exporting plans, and the chats behind them.

use super::*;

#[tokio::test]
async fn running_save_command_persists_plan_without_user_message() {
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
    app.plan = sample_plan("Runnable save");
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/save",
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
    assert!(
        !app.transcript
            .iter()
            .any(|item| matches!(item, TranscriptItem::UserMessage { text } if text == "/save"))
    );
    let saved_id = app
        .session
        .saved_plan_id
        .expect("/save should bind the canvas to the new library entry");
    assert_eq!(
        storage
            .load_saved_plan(saved_id)
            .await
            .unwrap()
            .expect("plan should be saved")
            .plan
            .title,
        "Runnable save"
    );
}

#[tokio::test]
async fn save_and_plans_commands_persist_and_open_project_picker() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let current_session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let active_session_id = Arc::new(Mutex::new(Some(current_session_id)));
    let mut current_session_id_mut = current_session_id;
    let mut signatures = PersistedSnapshotSignatures {
        transcript: 0,
        plan: 0,
        todo: 0,
        context: 0,
        context_controls: 0,
        usage: 0,
        ..Default::default()
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Plan library");

    apply_persistence_command(
        PersistenceCommand::SavePlan,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: session_store.clone(),
            registry: registry.clone(),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();

    let saved_id = app
        .session
        .saved_plan_id
        .expect("saving should bind the canvas to the new library entry");
    assert_eq!(
        storage
            .load_saved_plan(saved_id)
            .await
            .unwrap()
            .expect("plan should be saved")
            .plan
            .title,
        "Plan library"
    );

    apply_persistence_command(
        PersistenceCommand::Plans,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store,
            registry,
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id,
        },
        &mut state,
    )
    .await
    .unwrap();

    assert!(matches!(
        app.modal,
        Some(ModalKind::Picker(crate::tui::event::PickerModal::PlanPicker { ref plans, cursor: 0, .. }))
            if plans.len() == 1 && plans[0].title == "Plan library"
    ));
}

#[tokio::test]
async fn save_command_rejects_untitled_or_empty_plans() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let current_session_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let mut current_session_id_mut = current_session_id;
    let mut signatures = PersistedSnapshotSignatures {
        transcript: 0,
        plan: 0,
        todo: 0,
        context: 0,
        context_controls: 0,
        usage: 0,
        ..Default::default()
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.set_session_toast("Saved plan #1: Earlier draft.");

    let err = apply_persistence_command(
        PersistenceCommand::SavePlan,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(SessionStore::default())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
        },
        &mut state,
    )
    .await
    .unwrap_err();

    assert!(err.to_string().contains("untitled plan"));
    assert_eq!(
        app.notices
            .session_toast
            .as_ref()
            .map(|toast| toast.text.as_str()),
        Some("Plan save unconfirmed. See chat.")
    );
}

#[tokio::test]
async fn export_command_writes_plan_markdown_to_relative_path() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, current_session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current_session_id_mut = current_session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.view = View::Plan;
    app.plan = sample_plan("Exported plan");

    assert_eq!(
        persistence_command("/export plans/current.md"),
        Some(PersistenceCommand::ExportPlan("plans/current.md"))
    );
    apply_persistence_command(
        PersistenceCommand::ExportPlan("plans/current.md"),
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: Arc::new(Mutex::new(SessionStore::default())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
        },
        &mut state,
    )
    .await
    .unwrap();

    let exported = tokio::fs::read_to_string(temp_dir.path().join("plans/current.md"))
        .await
        .unwrap();
    assert_eq!(exported, format!("{}\n", app.plan.to_markdown()));
    assert!(app.transcript.is_empty());
    assert_eq!(
        app.notices
            .session_toast
            .as_ref()
            .map(|toast| toast.text.as_str()),
        Some("Exported plan to plans/current.md.")
    );
    assert_eq!(app.session.saved_plan_id, None);
}

#[tokio::test]
async fn isolated_export_writes_to_workspace_but_uses_source_session_identity() {
    let root = tempfile::TempDir::new().unwrap();
    let source_root = root.path().join("source");
    let workspace_root = root.path().join("worktree");
    std::fs::create_dir_all(&source_root).unwrap();
    std::fs::create_dir_all(&workspace_root).unwrap();
    let (storage, current_session_id) = storage_with_active_session(&source_root).await;
    let mut current_session_id_mut = current_session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.view = View::Plan;
    app.plan = sample_plan("Isolated export");
    app.workspace.project_root = workspace_root.clone();

    apply_persistence_command(
        PersistenceCommand::ExportPlan("plans/current.md"),
        &mut app,
        persistence_deps(&storage, &source_root, current_session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(workspace_root.join("plans/current.md").is_file());
    assert!(!source_root.join("plans/current.md").exists());
    assert_eq!(
        storage
            .session_summary(current_session_id)
            .await
            .unwrap()
            .unwrap()
            .project_path,
        crate::storage::canonical_project_path(&source_root)
    );
}

#[tokio::test]
async fn export_command_rejects_unsafe_or_existing_targets() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, current_session_id) = storage_with_active_session(temp_dir.path()).await;
    tokio::fs::write(temp_dir.path().join("existing.md"), "keep")
        .await
        .unwrap();
    let mut current_session_id_mut = current_session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.view = View::Plan;
    app.plan = sample_plan("Export guards");

    // Without a target the command waits in the input, outside the chat.
    let items = app.transcript.len();
    for (view, command) in [(View::Agent, "/export session"), (View::Plan, "/export ")] {
        app.view = view;
        app.composer.set_text(String::new());
        apply_persistence_command(
            PersistenceCommand::ExportPlan(""),
            &mut app,
            persistence_deps(&storage, temp_dir.path(), current_session_id),
            &mut state,
        )
        .await
        .unwrap();
        assert_eq!(app.input(), command);
    }
    assert_eq!(app.transcript.len(), items);

    let err = apply_persistence_command(
        PersistenceCommand::ExportPlan("../outside.md"),
        &mut app,
        persistence_deps(&storage, temp_dir.path(), current_session_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("inside the workdir"));

    let absolute = temp_dir.path().join("absolute.md").display().to_string();
    let err = apply_persistence_command(
        PersistenceCommand::ExportPlan(&absolute),
        &mut app,
        persistence_deps(&storage, temp_dir.path(), current_session_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("relative to the workdir"));

    let err = apply_persistence_command(
        PersistenceCommand::ExportPlan("existing.md"),
        &mut app,
        persistence_deps(&storage, temp_dir.path(), current_session_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("already exists"));
    assert_eq!(
        tokio::fs::read_to_string(temp_dir.path().join("existing.md"))
            .await
            .unwrap(),
        "keep"
    );

    #[cfg(unix)]
    {
        let outside = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), temp_dir.path().join("linked")).unwrap();
        let err = apply_persistence_command(
            PersistenceCommand::ExportPlan("linked/plan.md"),
            &mut app,
            persistence_deps(&storage, temp_dir.path(), current_session_id),
            &mut state,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("inside the workdir"));
    }
}

#[tokio::test]
async fn export_command_requires_plan_view_and_non_empty_plan() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, current_session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current_session_id_mut = current_session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id_mut,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Wrong view");

    let err = apply_persistence_command(
        PersistenceCommand::ExportPlan("plan.md"),
        &mut app,
        persistence_deps(&storage, temp_dir.path(), current_session_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("/export session"));
    assert!(err.to_string().contains("switch to Plan view"));

    app.view = View::Plan;
    app.plan = crate::plan::PlanDoc::default();
    let err = apply_persistence_command(
        PersistenceCommand::ExportPlan("plan.md"),
        &mut app,
        persistence_deps(&storage, temp_dir.path(), current_session_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("empty plan"));
}

#[tokio::test]
async fn clean_saved_plan_open_failure_does_not_hide_the_error_behind_the_picker() {
    let dir = tempfile::TempDir::new().unwrap();
    let (storage, mut current) = storage_with_active_session(dir.path()).await;
    let original = current;
    let plan = storage
        .save_plan_to_library(current, None, &sample_plan("Parser graph"), None)
        .await
        .unwrap();
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_attachment BEFORE UPDATE OF source_plan_id ON sessions
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (sender, _receiver) = mpsc::unbounded_channel();
    let deps = runtime_action_deps(
        &storage,
        dir.path(),
        current,
        Arc::new(Mutex::new(SessionStore::default())),
        sender.clone(),
    );
    let mut tasks = TaskController::new(sender);
    let mut app = app();
    app.set_session_identity(current, "Current", "");
    app.modal = Some(ModalKind::Picker(
        crate::tui::event::PickerModal::PlanOpenChoice { plan, cursor: 0 },
    ));
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let result = handle_runtime_action(
        AppAction::Picker(crate::tui::event::PickerAction::PlanOpenChoiceSubmit),
        &mut app,
        &mut tasks,
        deps,
        &mut state,
    )
    .await;
    assert!(matches!(result, RuntimeActionResult::Handled));
    assert!(app.modal.is_none());
    assert_eq!(current, original);
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::CommandOutput { kind: CommandOutputKind::Error, text })
            if text.contains("/doctor") && !text.contains("private plan marker")
    ));
}

#[tokio::test]
async fn clean_saved_plan_open_preserves_the_outgoing_session_on_write_failure() {
    for trigger in [
        "CREATE TRIGGER reject_open BEFORE INSERT ON transcript_blocks
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
        "CREATE TRIGGER reject_open BEFORE UPDATE OF source_plan_id ON sessions
         WHEN NEW.source_plan_id IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
        "CREATE TRIGGER reject_open BEFORE INSERT ON plans WHEN NEW.title = 'Incoming'
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (storage, old) = storage_with_active_session(dir.path()).await;
        let library = storage
            .save_session_plan_to_library(old, &sample_plan("Original"))
            .await
            .unwrap();
        let incoming = storage
            .save_plan_to_library(old, None, &sample_plan("Incoming"), None)
            .await
            .unwrap();
        let deps = persistence_deps(&storage, dir.path(), old);
        let agent = deps.agent.clone();
        let active = deps.active_session_id.clone();
        let canvas = deps.plan_store.clone();
        let mut app = app();
        app.set_session_identity(old, "Current", "");
        app.session.saved_plan_id = Some(library.id);
        app.transcript.push(TranscriptItem::UserMessage {
            text: "keep me".into(),
        });
        app.plan = sample_plan("Dirty working copy");
        *canvas.lock().await = app.plan.clone();
        let context = {
            let mut agent = agent.lock().await;
            agent.set_episode_store(crate::episode::SharedEpisodeStore::default());
            agent
                .run(
                    "keep me",
                    tokio_util::sync::CancellationToken::new(),
                    Arc::new(NullSink),
                )
                .await
                .unwrap();
            agent.context_message_snapshot()
        };
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let mut current = old;
        let mut signatures = zero_signatures();
        let mut state = PersistenceCommandState {
            current_session_id: &mut current,
            signatures: &mut signatures,
        };
        let error = open_saved_plan_clean(incoming.id, &mut app, deps, &mut state)
            .await
            .unwrap_err();
        assert_eq!(current, old);
        assert_eq!(*active.lock().await, Some(old));
        assert_eq!(app.session.id, Some(old));
        assert_eq!(app.session.saved_plan_id, Some(library.id));
        assert_eq!(app.plan.title, "Dirty working copy");
        assert_eq!(*canvas.lock().await, app.plan);
        assert_eq!(
            agent.lock().await.context_message_snapshot().messages,
            context.messages
        );
        assert!(agent.lock().await.active_episode_seq().is_some());
        let message = format!("{error:#}");
        assert!(message.contains("/doctor"), "{message}");
        assert!(
            !message.contains("private plan marker")
                && !message.contains("error returned from database")
        );
        let mut tx = storage.begin_write().await.unwrap();
        let ids = sqlx::query_scalar::<_, i64>("SELECT id FROM sessions")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(ids, [old.as_i64()]);
        tx.commit().await.unwrap();
        let saved = storage.load_session_snapshot(old).await.unwrap().unwrap();
        assert_eq!(saved.summary.status, SessionStatus::Active);
        assert_eq!(saved.summary.source_plan_id, Some(library.id));
        if !trigger.contains("transcript_blocks") {
            assert_eq!(saved.plan, app.plan);
            assert_eq!(
                saved.episodes[0].status(),
                crate::episode::EpisodeStatus::Active
            );
        }
        assert_eq!(
            storage
                .load_saved_plan(library.id)
                .await
                .unwrap()
                .unwrap()
                .plan
                .title,
            "Original"
        );
    }
}

#[tokio::test]
async fn clean_saved_plan_open_rejects_another_project_even_with_a_known_id() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let (storage, old) = storage_with_active_session(dir.path()).await;
    let source = storage
        .start_session(
            other.path(),
            "codex",
            "test-model",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let saved = storage
        .save_plan_to_library(source, None, &sample_plan("Foreign plan"), None)
        .await
        .unwrap();
    let mut current = old;
    let mut app = app();
    app.set_session_identity(old, "Current", "");
    open_saved_plan_clean(
        saved.id,
        &mut app,
        persistence_deps(&storage, dir.path(), old),
        &mut PersistenceCommandState {
            current_session_id: &mut current,
            signatures: &mut zero_signatures(),
        },
    )
    .await
    .unwrap();
    assert_eq!(current, old);
    assert_eq!(app.session.id, Some(old));
    assert!(app.plan.is_empty());
    assert!(app.session.saved_plan_id.is_none());
}

#[tokio::test]
async fn clean_saved_plan_open_keeps_queued_work_with_its_original_session() {
    use crate::tui::event::QueueAction;
    let dir = tempfile::tempdir().unwrap();
    let (storage, old) = storage_with_active_session(dir.path()).await;
    let saved = storage
        .save_plan_to_library(old, None, &sample_plan("Incoming"), None)
        .await
        .unwrap();
    for action in [
        QueueAction::QueueNextInput {
            id: 1,
            text: "keep me".into(),
            content: crate::tui::app::ComposerContent::default(),
            mode: AgentMode::Coding,
        },
        QueueAction::QueueDeferredCommand {
            input: "/review".into(),
            label: "/review".into(),
        },
    ] {
        let mut current = old;
        let mut app = app();
        app.reduce(AppAction::Input(InputAction::Queue(action)));
        let error = open_saved_plan_clean(
            saved.id,
            &mut app,
            persistence_deps(&storage, dir.path(), old),
            &mut PersistenceCommandState {
                current_session_id: &mut current,
                signatures: &mut zero_signatures(),
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("queued"));
        assert_eq!(current, old);
        assert_eq!(
            app.queue.queued_inputs.len() + app.queue.deferred_commands.len(),
            1
        );
    }
}

#[tokio::test]
async fn clean_saved_plan_open_refuses_a_busy_source_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let (storage, current_id) = storage_with_active_session(dir.path()).await;
    let saved = storage
        .save_plan_to_library(current_id, None, &sample_plan("Fallback"), None)
        .await
        .unwrap();
    let mut current = current_id;
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut zero_signatures(),
    };
    let mut app = app();
    // A missing source also enters clean-open. Reject before clearing an
    // active task, even if a stale picker submission reaches this layer.
    let mut missing = saved;
    missing.source_session_id = None;
    app.task_state = TaskState::Command;
    open_saved_plan(
        missing,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        persistence_deps(&storage, dir.path(), current_id),
        &mut state,
    )
    .await
    .unwrap_err();
    assert_eq!(*state.current_session_id, current_id);
    assert_eq!(app.task_state, TaskState::Command);
}

#[tokio::test]
async fn clean_saved_plan_open_creates_new_empty_session_with_loaded_plan() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let source_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let plan = sample_plan("Clean open plan");
    let saved = storage
        .save_plan_to_library(source_id, None, &plan, Some("main"))
        .await
        .unwrap();
    let current_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let active_session_id = Arc::new(Mutex::new(Some(current_id)));
    let plan_store = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures {
        transcript: 99,
        plan: 99,
        todo: 99,
        context: 99,
        context_controls: 99,
        usage: 99,
        verification: 99,
        self_review: 99,
        episodes: 99,
        read_folders: 0,
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.transcript.push(TranscriptItem::UserMessage {
        text: "/plans".to_string(),
    });

    let agent = test_agent(Box::new(CompleteProvider));
    {
        let mut guard = agent.lock().await;
        guard.set_episode_store(crate::episode::SharedEpisodeStore::default());
        guard
            .run(
                "old task",
                tokio_util::sync::CancellationToken::new(),
                Arc::new(NullSink),
            )
            .await
            .unwrap();
    }
    // A second registration after commit can leave a half-switched UI.
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_repeat_heartbeat BEFORE UPDATE OF last_heartbeat_ms ON sessions
         WHEN OLD.last_heartbeat_ms IS NOT NULL AND NEW.last_heartbeat_ms IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'registered twice'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    open_saved_plan_clean(
        saved.id,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
            memory: None,
            session_store: Arc::new(Mutex::new(SessionStore::default())),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: plan_store.clone(),
            project_root: temp_dir.path(),
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();

    assert_ne!(*state.current_session_id, current_id);
    assert_eq!(
        *active_session_id.lock().await,
        Some(*state.current_session_id)
    );
    assert_eq!(app.session.saved_plan_id, Some(saved.id));
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(
        agent.lock().await.active_persona().builtin(),
        Some(AgentMode::Planning)
    );
    assert_eq!(app.view, View::Plan);
    assert!(app.transcript.is_empty());
    assert_eq!(app.plan.title, "Clean open plan");
    assert_eq!(plan_store.lock().await.title, "Clean open plan");
    let opened = storage
        .load_session_snapshot(*state.current_session_id)
        .await
        .unwrap()
        .expect("clean-open session should persist");
    assert_eq!(opened.summary.source_plan_id, Some(saved.id));
    let next = *state.current_session_id;
    assert_eq!(app.session.id, Some(next));
    assert_eq!(opened.summary.kind, crate::storage::SessionKind::Task);
    assert_eq!(opened.plan, plan);
    assert_eq!(
        storage.session_agent_mode(next).await.unwrap().as_deref(),
        Some("planning")
    );
    assert_eq!(state.signatures.transcript, 0);
    assert_eq!(state.signatures.plan, plan_signature(&plan));
    let old = storage.load_episodes(current_id).await.unwrap();
    assert_eq!(
        old[0].close_reason(),
        Some(crate::episode::EpisodeCloseReason::HardBoundary)
    );
    let guard = agent.lock().await;
    assert!(guard.episodes_snapshot().unwrap().is_empty());
    guard.goal.set("new plan goal").await.unwrap();
    assert!(storage.current_goal(next).await.unwrap().is_some());
    assert!(storage.current_goal(current_id).await.unwrap().is_none());
}

#[tokio::test]
async fn resume_session_restores_active_saved_plan_association() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    let plan_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let saved = storage
        .save_plan_to_library(plan_id, None, &sample_plan("Resume link"), Some("main"))
        .await
        .unwrap();
    let execution_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .set_session_source_plan(execution_id, Some(saved.id))
        .await
        .unwrap();
    let current_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "current-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let active_session_id = Arc::new(Mutex::new(Some(current_id)));
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures {
        transcript: 0,
        plan: 0,
        todo: 0,
        context: 0,
        context_controls: 0,
        usage: 0,
        ..Default::default()
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();

    resume_session(
        execution_id,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store,
            registry,
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id,
        },
        &mut state,
    )
    .await
    .unwrap();

    assert_eq!(app.session.saved_plan_id, Some(saved.id));
    assert_eq!(*state.current_session_id, execution_id);
}

async fn active_session_with_saved_source(
    root: &Path,
) -> (Storage, SessionId, crate::storage::SavedPlanSummary) {
    let (storage, current) = storage_with_active_session(root).await;
    let source = storage
        .start_session(root, "codex", "test-model", ReasoningSelection::default())
        .await
        .unwrap();
    let plan = storage
        .save_plan_to_library(source, None, &sample_plan("From library"), None)
        .await
        .unwrap();
    storage
        .mark_session_status(source, SessionStatus::Completed)
        .await
        .unwrap();
    (storage, current, plan)
}

#[tokio::test]
async fn saved_plan_source_resume_rejects_failed_writes_before_the_session_switch() {
    for trigger in [
        "CREATE TRIGGER reject_resume BEFORE INSERT ON transcript_blocks
         BEGIN SELECT RAISE(ABORT, 'private source marker'); END",
        "CREATE TRIGGER reject_resume BEFORE UPDATE OF source_plan_id ON sessions
         WHEN NEW.source_plan_id IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'private source marker'); END",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (storage, old, plan) = active_session_with_saved_source(dir.path()).await;
        let target = plan.source_session_id.unwrap();
        let mut tx = storage.begin_write().await.unwrap();
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let (sender, _receiver) = mpsc::unbounded_channel();
        let deps = runtime_action_deps(
            &storage,
            dir.path(),
            old,
            Arc::new(Mutex::new(authorized_codex_store())),
            sender.clone(),
        );
        let mut tasks = TaskController::new(sender);
        let mut app = app();
        app.set_session_identity(old, "Current", "");
        app.transcript.push(TranscriptItem::UserMessage {
            text: "keep me".into(),
        });
        app.plan = sample_plan("Dirty working copy");
        *deps.plan_store.lock().await = app.plan.clone();
        app.modal = Some(ModalKind::Picker(
            crate::tui::event::PickerModal::PlanOpenChoice { plan, cursor: 1 },
        ));
        let mut current = old;
        let mut signatures = zero_signatures();
        handle_runtime_action(
            AppAction::Picker(PickerAction::PlanOpenChoiceSubmit),
            &mut app,
            &mut tasks,
            deps.clone(),
            &mut PersistenceCommandState {
                current_session_id: &mut current,
                signatures: &mut signatures,
            },
        )
        .await;
        assert_eq!(current, old);
        assert_eq!(*deps.active_session_id.lock().await, Some(old));
        assert_eq!(app.session.id, Some(old));
        assert_eq!(app.active_mode(), AgentMode::Coding);
        assert_eq!(app.plan.title, "Dirty working copy");
        assert_eq!(*deps.plan_store.lock().await, app.plan);
        assert!(app.modal.is_none());
        assert!(matches!(app.transcript.last(),
            Some(TranscriptItem::CommandOutput { kind: CommandOutputKind::Error, text })
                if text.contains("/doctor") && !text.contains("private source marker")
        ));
        let saved = storage.load_session_snapshot(old).await.unwrap().unwrap();
        assert_eq!(saved.summary.status, SessionStatus::Active);
        if trigger.contains("source_plan_id") {
            assert_eq!(saved.plan, app.plan);
        } else {
            assert_eq!(signatures, zero_signatures());
        }
        let source = storage.session_summary(target).await.unwrap().unwrap();
        assert_eq!(source.status, SessionStatus::Completed);
        assert!(source.source_plan_id.is_none());
        assert!(!storage.is_session_live(target).await.unwrap());
    }
}

#[tokio::test]
async fn saved_plan_source_resume_validates_the_already_active_source_without_resetting_it() {
    let dir = tempfile::tempdir().unwrap();
    let (storage, old, mut stale) = active_session_with_saved_source(dir.path()).await;
    let saved = storage
        .save_plan_to_library(old, None, &sample_plan("Earlier copy"), None)
        .await
        .unwrap();
    let mut current = old;
    let mut app = app();
    app.set_session_identity(old, "Working", "");
    app.plan = sample_plan("Keep my unsaved edits");
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut zero_signatures(),
    };
    stale.source_session_id = Some(old);
    open_saved_plan(
        stale,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        persistence_deps(&storage, dir.path(), old),
        &mut state,
    )
    .await
    .unwrap_err();
    assert!(app.session.saved_plan_id.is_none());
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert!(
        storage
            .session_summary(old)
            .await
            .unwrap()
            .unwrap()
            .source_plan_id
            .is_none()
    );
    let saved_id = saved.id;
    open_saved_plan(
        saved,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        persistence_deps(&storage, dir.path(), old),
        &mut state,
    )
    .await
    .unwrap();
    assert_eq!(current, old);
    assert_eq!(app.plan.title, "Keep my unsaved edits");
    assert_eq!(app.session.saved_plan_id, Some(saved_id));
    assert_eq!(
        storage
            .session_summary(old)
            .await
            .unwrap()
            .unwrap()
            .source_plan_id,
        Some(saved_id)
    );
    assert_eq!(app.active_mode(), AgentMode::Planning);
}

#[tokio::test]
async fn saved_plan_source_resume_reports_unreadable_results_after_a_successful_switch() {
    let dir = tempfile::tempdir().unwrap();
    let (storage, old, plan) = active_session_with_saved_source(dir.path()).await;
    let source = plan.source_session_id.unwrap();
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "INSERT INTO recovery_points
         (id, project_path, repository_path, worktree_path, baseline_ref, source_index_tree, state, created_at_ms, updated_at_ms)
         VALUES ('broken-child', 'project', 'repo', 'other', 'base', 'tree', 'ready', 1, 1)",
    ).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO subagent_checkouts
         (recovery_id, session_id, batch_id, task_id, agent, needs_json, slot, setup)
         VALUES ('broken-child', ?, 'batch', '1', 'agent', 'invalid', 1, 'ready')",
    )
    .bind(source.as_i64())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut app = app();
    let mut current = old;
    let mut deps = persistence_deps(&storage, dir.path(), old);
    deps.session_store = Arc::new(Mutex::new(authorized_codex_store()));
    let saved_id = plan.id;
    open_saved_plan(
        plan,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        deps,
        &mut PersistenceCommandState {
            current_session_id: &mut current,
            signatures: &mut zero_signatures(),
        },
    )
    .await
    .unwrap();
    assert_eq!(current, source);
    assert_eq!(app.session.id, Some(source));
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(app.session.saved_plan_id, Some(saved_id));
    assert!(matches!(app.transcript.last(),
        Some(TranscriptItem::CommandOutput { kind: CommandOutputKind::Error, text })
            if text.contains("resumed") && text.contains("/doctor") && !text.contains("line 1 column")
    ));
}

#[tokio::test]
async fn refused_saved_plan_source_resume_leaves_the_current_persona_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (storage, old) = storage_with_active_session(dir.path()).await;
    let source = storage
        .start_session(
            dir.path(),
            "codex",
            "test-model",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let saved = storage
        .save_plan_to_library(source, None, &sample_plan("Source"), None)
        .await
        .unwrap();
    // The picker was already open when a different client forgot the source.
    assert_eq!(
        storage.forget_session(dir.path(), source).await.unwrap(),
        ForgetSessionOutcome::Forgotten
    );
    let deps = persistence_deps(&storage, dir.path(), old);
    let agent = deps.agent.clone();
    let mut current = old;
    let mut app = app();
    app.set_session_identity(old, "Current", "");
    open_saved_plan(
        saved,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        deps,
        &mut PersistenceCommandState {
            current_session_id: &mut current,
            signatures: &mut zero_signatures(),
        },
    )
    .await
    .unwrap();
    assert_eq!(current, old);
    assert_eq!(app.session.id, Some(old));
    assert!(app.session.saved_plan_id.is_none());
    assert_eq!(app.view, View::Agent);
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert_eq!(
        agent.lock().await.active_persona().builtin(),
        Some(AgentMode::Coding)
    );
}

#[tokio::test]
async fn saved_plan_source_resume_restores_source_session_and_tracks_plan() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    let source_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "source-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .replace_transcript_snapshot(
            source_id,
            &[crate::protocol::TranscriptItem::UserMessage {
                text: "source context".to_string(),
            }],
        )
        .await
        .unwrap();
    let saved = storage
        .save_plan_to_library(source_id, None, &sample_plan("Resume source"), Some("main"))
        .await
        .unwrap();
    let current_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "current-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let active_session_id = Arc::new(Mutex::new(Some(current_id)));
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures {
        transcript: 0,
        plan: 0,
        todo: 0,
        context: 0,
        context_controls: 0,
        usage: 0,
        ..Default::default()
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();

    let saved_id = saved.id;
    open_saved_plan(
        saved,
        PlanOpenMode::ResumeSourceSession,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store,
            registry,
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();

    assert_eq!(
        storage
            .session_summary(source_id)
            .await
            .unwrap()
            .unwrap()
            .source_plan_id,
        Some(saved_id)
    );
    assert_eq!(
        storage
            .session_agent_mode(source_id)
            .await
            .unwrap()
            .as_deref(),
        Some("planning")
    );
    assert_eq!(*state.current_session_id, source_id);
    assert_eq!(app.session.saved_plan_id, Some(saved_id));
    assert_eq!(app.view, View::Plan);
    assert!(app.transcript.iter().any(|item| {
        matches!(item, TranscriptItem::UserMessage { text } if text == "source context")
    }));
}

#[tokio::test]
async fn mark_started_saved_plan_links_current_execution_session() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let plan_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let execution_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let saved = storage
        .save_plan_to_library(plan_id, None, &sample_plan("Start link"), Some("main"))
        .await
        .unwrap();
    let mut app = app();
    app.session.saved_plan_id = Some(saved.id);

    mark_started_saved_plan(&mut app, &storage, execution_id).await;

    let summary = storage
        .load_saved_plan(saved.id)
        .await
        .unwrap()
        .expect("saved plan should load")
        .summary;
    assert_eq!(summary.status, crate::storage::SavedPlanStatus::Started);
    assert_eq!(summary.execution_session_id, Some(execution_id));
    assert!(app.transcript.is_empty());
}
