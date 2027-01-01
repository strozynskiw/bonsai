//! Picking, resuming, renaming and forking chats.

use super::*;

#[tokio::test]
async fn running_sessions_command_opens_picker() {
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
        "/sessions",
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
    assert!(matches!(
        app.modal,
        Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(ref picker))) if picker.cursor == 0 && picker.rows().len() == 0
    ));
    assert!(app.queue.queued_inputs.is_empty());
}

#[tokio::test]
async fn session_picker_delete_end_to_end() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, current_id) = storage_with_active_session(temp_dir.path()).await;
    // Create a second session to delete
    let session_to_delete = storage
        .start_session(
            temp_dir.path(),
            "anthropic",
            "claude-sonnet-4-5",
            ReasoningSelection::default(),
        )
        .await
        .unwrap();
    // End the session so it's forgettable (not live)
    storage
        .mark_session_status(session_to_delete, crate::storage::SessionStatus::Completed)
        .await
        .unwrap();

    let mut current_session_id = current_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let yolo_mode = crate::yolo::YoloMode::new();

    // Open the session picker
    let mut app = app();
    let handled = handle_running_slash_command(
        "/sessions",
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            session_store: session_store.clone(),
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
    // Picker shows 1 session (current active is filtered out)
    assert!(matches!(
        app.modal,
        Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(ref picker))) if picker.cursor == 0 && picker.rows().len() == 1
    ));

    // Simulate Delete keypress: dispatch SessionPickerDeleteSelected
    let result = handle_runtime_action(
        AppAction::Picker(PickerAction::SessionPickerDeleteSelected),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            current_id,
            session_store.clone(),
            runtime_tx.clone(),
        ),
        &mut state,
    )
    .await;
    assert!(matches!(result, RuntimeActionResult::Handled));

    // Confirm modal should be open
    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Confirm(
                crate::tui::event::ConfirmModal::SessionDelete { .. }
            ))
        ),
        "expected SessionDeleteConfirm modal, got {:?}",
        app.modal
    );

    // Simulate Enter/Y: dispatch SessionDeleteConfirmSubmit
    let result = handle_runtime_action(
        AppAction::Picker(PickerAction::SessionDeleteConfirmSubmit),
        &mut app,
        &mut tasks,
        runtime_action_deps(
            &storage,
            temp_dir.path(),
            current_id,
            session_store,
            runtime_tx,
        ),
        &mut state,
    )
    .await;
    assert!(matches!(result, RuntimeActionResult::Handled));

    // Picker refreshed with only the current session
    let (sessions_after, cursor_after) = match &app.modal {
        Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(picker))) => {
            (picker.rows(), picker.cursor)
        }
        other => panic!("expected SessionPicker after delete, got {other:?}"),
    };
    assert_eq!(sessions_after.len(), 0, "deleted session should be gone");
    assert_eq!(cursor_after, 0);
}

#[tokio::test]
async fn sessions_command_opens_project_picker_empty_state() {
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

    apply_persistence_command(
        PersistenceCommand::Sessions,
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
        Some(ModalKind::Picker(crate::tui::event::PickerModal::SessionPicker(ref picker))) if picker.cursor == 0 && picker.rows().len() == 0
    ));
}

#[tokio::test]
async fn rename_saves_the_title_or_leaves_the_current_one_to_edit() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let mut id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let session = id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut id,
        signatures: &mut signatures,
    };
    let mut app = app();
    let deps = || PersistenceCommandDeps {
        storage: &storage,
        agent: test_agent(Box::new(CompleteProvider)),
        memory: None,
        session_store: Arc::new(Mutex::new(SessionStore::default())),
        registry: Arc::new(ProviderRegistry::default_registry()),
        model_catalog: test_model_catalog(),
        todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
        plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
        project_root: temp_dir.path(),
        active_session_id: Arc::new(Mutex::new(Some(session))),
    };

    let rename = PersistenceCommand::Rename("  Fix  the parser ");
    apply_persistence_command(rename, &mut app, deps(), &mut state)
        .await
        .unwrap();
    assert_eq!(app.session.summary, "Fix the parser");
    let saved = storage.session_summary(session).await.unwrap().unwrap();
    assert_eq!(saved.summary, "Fix the parser");

    app.composer.set_text(String::new());
    apply_persistence_command(PersistenceCommand::Rename(""), &mut app, deps(), &mut state)
        .await
        .unwrap();
    assert_eq!(app.composer.text, "/rename Fix the parser ");

    let wrong = PersistenceCommand::Rename("bad \u{1b}[31m");
    assert!(
        apply_persistence_command(wrong, &mut app, deps(), &mut state)
            .await
            .is_err()
    );
    assert_eq!(app.session.summary, "Fix the parser");
}

#[tokio::test]
async fn fork_picker_creates_a_session_to_reopen_only_in_a_trusted_project() {
    let root = tempfile::TempDir::new().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    let storage = Storage::open_at(root.path().join("bonsai.db"))
        .await
        .unwrap();
    let parent = storage
        .start_session(
            &project,
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    let mut app = app();
    app.workspace.project_root = project.clone();
    for text in ["kept", "left out"] {
        app.transcript.push(TranscriptItem::UserMessage {
            text: text.to_string(),
        });
    }
    let conversation = crate::agent::ContextMessageSnapshot {
        messages: Vec::new(),
        ids: Vec::new(),
    };
    let checkpoint = storage
        .begin_turn_checkpoint(parent, &project, 1, "left out", &conversation, None)
        .await
        .unwrap();
    let picker = || {
        Some(ModalKind::Picker(
            crate::tui::event::PickerModal::ForkPicker {
                checkpoints: vec![(checkpoint, "left out".to_string())],
                cursor: 0,
                isolated: false,
            },
        ))
    };
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let deps = runtime_action_deps(
        &storage,
        &project,
        parent,
        Arc::new(Mutex::new(SessionStore::default())),
        runtime_tx,
    );
    let mut current = parent;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let submit = || AppAction::Effect(EffectAction::ForkSubmit);

    app.modal = picker();
    handle_runtime_action(submit(), &mut app, &mut tasks, deps.clone(), &mut state).await;
    assert!(app.modal.is_none());
    assert_eq!(app.session.reopen, None);
    assert_eq!(app.task_state, TaskState::Idle);
    assert!(storage.list_recovery_points(10).await.unwrap().is_empty());

    let project_id = storage.ensure_project(&project).await.unwrap();
    crate::workspace_trust::WorkspaceTrustGate::load(storage.clone(), project_id)
        .await
        .unwrap()
        .set_state(crate::workspace_trust::WorkspaceTrust::Trusted)
        .await
        .unwrap();
    app.modal = picker();
    handle_runtime_action(submit(), &mut app, &mut tasks, deps, &mut state).await;
    let fork = app.session.reopen.expect("the fork should open next");
    assert_eq!(app.task_state, TaskState::Exiting);
    let summary = storage.session_summary(fork).await.unwrap().unwrap();
    assert_eq!(summary.forked_from, Some(parent));
    assert_eq!(
        crate::tui::session_picker::session_title(&summary),
        format!("Fork of #{parent}")
    );
    let saved = storage.load_session_snapshot(fork).await.unwrap().unwrap();
    assert_eq!(saved.transcript.len(), 1, "the selected prompt is left out");

    // The fork offers that prompt until it has a turn of its own.
    let rows = ["kept", "left out"]
        .map(|text| crate::protocol::TranscriptItem::UserMessage { text: text.into() });
    storage
        .replace_transcript_snapshot(parent, &rows)
        .await
        .unwrap();
    assert_eq!(
        storage.fork_prompt(fork).await.unwrap().as_deref(),
        Some("left out")
    );
    assert_eq!(storage.fork_prompt(parent).await.unwrap(), None);
    storage
        .begin_turn_checkpoint(fork, &project, 1, "another way", &conversation, None)
        .await
        .unwrap();
    assert_eq!(storage.fork_prompt(fork).await.unwrap(), None);

    // Startup only names the command; a running session can move there.
    app.session.reopen = None;
    app.task_state = TaskState::Idle;
    let resume_deps = || PersistenceCommandDeps {
        session_store: Arc::new(Mutex::new(authorized_codex_store())),
        ..persistence_deps(&storage, &project, parent)
    };
    resume_session(fork, &mut app, resume_deps(), &mut state)
        .await
        .unwrap();
    assert_eq!(app.session.reopen, None);
    assert_eq!(app.task_state, TaskState::Idle);
    resume_session_or_reopen(
        fork,
        &mut app,
        resume_deps(),
        &mut state,
        OtherCheckout::Reopen,
    )
    .await
    .unwrap();
    if cfg!(windows) {
        // Nothing replaces a running program there; a message names the command.
        assert_eq!(app.session.reopen, None);
        return;
    }
    assert_eq!(app.session.reopen, Some(fork));
    assert_eq!(app.task_state, TaskState::Exiting);
    assert_eq!(
        *state.current_session_id, parent,
        "nothing switched in place"
    );
}

#[tokio::test]
async fn blocked_task_header_survives_resume_and_resets_on_the_next_run() {
    use crate::agent::{CompletionFailureOutcome, CompletionGap, CompletionGuardFailure};
    use crate::storage::{TaskOutcome, TaskTerminalReason, TaskTerminalReasonCode};
    use crate::tui::event::AgentRunOutcome;
    use ratatui::backend::TestBackend;

    let project = tempfile::tempdir().unwrap();
    let (storage, mut current) = storage_with_active_session(project.path()).await;
    let id = storage
        .start_session(
            project.path(),
            "codex",
            "test-model",
            ReasoningSelection::Default,
        )
        .await
        .unwrap();
    let task = storage
        .start_task_run(id, None, "Read notes")
        .await
        .unwrap();
    let reason = TaskTerminalReason::new(TaskTerminalReasonCode::ExecutionFailure, "Denied");
    storage
        .finish_task_run(task.id, TaskOutcome::Blocked, Some(&reason))
        .await
        .unwrap();
    storage
        .mark_session_status(id, SessionStatus::Failed)
        .await
        .unwrap();

    let mut app = app();
    let deps = PersistenceCommandDeps {
        session_store: Arc::new(Mutex::new(authorized_codex_store())),
        ..persistence_deps(&storage, project.path(), current)
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut zero_signatures(),
    };
    resume_session(id, &mut app, deps, &mut state)
        .await
        .unwrap();

    let check_header = |app: &AppState, width, expected: &str| {
        let mut term = Terminal::new(TestBackend::new(width, 1)).unwrap();
        let frame = term
            .draw(|f| {
                let area = f.area();
                crate::tui::view::draw_header(f, area, app, true);
            })
            .unwrap();
        let text: String = frame
            .buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains(&format!("#{id} {expected}")), "{text}");
    };
    let run = |event| AppAction::Core(CoreAction::Runtime(RuntimeEvent::Run(event)));
    assert_eq!(app.session.status, SessionStatus::Failed);
    check_header(&app, 120, "blocked");
    check_header(&app, 49, "blocked");
    app.reduce(run(RunEvent::Started));
    check_header(&app, 120, "active");
    app.reduce(run(RunEvent::Finished(Ok(AgentRunOutcome::Incomplete(
        CompletionGuardFailure {
            outcome: CompletionFailureOutcome::Blocked,
            gaps: vec![CompletionGap::PermissionDenied("read".into())],
            detail: String::new(),
        },
    )))));
    check_header(&app, 49, "blocked");
    app.reduce(run(RunEvent::Started));
    app.reduce(run(RunEvent::Finished(Ok(AgentRunOutcome::Failed))));
    check_header(&app, 120, "failed");
}

#[tokio::test]
async fn resume_without_argument_restores_latest_prior_project_session() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let mut store = SessionStore::default();
    store.ensure_provider("codex");
    store.session_mut("codex").api_key = "codex-token".to_string();
    store.session_mut("codex").account_id = "codex-account".to_string();
    let session_store = Arc::new(Mutex::new(store));
    let prior_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "prior-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .replace_transcript_snapshot(
            prior_id,
            &[crate::protocol::TranscriptItem::UserMessage {
                text: "restore me".to_string(),
            }],
        )
        .await
        .unwrap();
    let prior_verification = sample_verification_run(1_700_000_001_000, "cargo test --workspace");
    let prior_review = sample_self_review_run(1_700_000_001_100, 8);
    storage
        .replace_verification_runs_snapshot(prior_id, std::slice::from_ref(&prior_verification))
        .await
        .unwrap();
    storage
        .replace_self_review_runs_snapshot(prior_id, std::slice::from_ref(&prior_review))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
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
        usage: 42,
        verification: 0,
        self_review: 0,
        episodes: 0,
        read_folders: 0,
    };
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    let agent = test_agent(Box::new(CompleteProvider));
    let outgoing_verification = sample_verification_run(1_700_000_002_000, "cargo test --locked");
    let outgoing_review = sample_self_review_run(1_700_000_002_100, 4);
    {
        let mut agent = agent.lock().await;
        agent.restore_verification_runs(vec![outgoing_verification.clone()]);
        agent.restore_self_review_runs(vec![outgoing_review.clone()]);
    }

    apply_persistence_command(
        PersistenceCommand::Resume(""),
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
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

    assert_eq!(*state.current_session_id, prior_id);
    assert_eq!(*active_session_id.lock().await, Some(prior_id));
    assert_eq!(
        storage
            .session_summary(current_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Completed
    );
    assert!(storage.is_session_live(prior_id).await.unwrap());
    assert_eq!(state.signatures.usage, 0);
    assert_eq!(app.model, "prior-model");
    assert!(app.transcript.iter().any(|item| {
        matches!(item, TranscriptItem::UserMessage { text } if text == "restore me")
    }));
    // test_agent has no surviving workspace. Preserve the recorded check
    // but do not claim that it verified the current files.
    use crate::verification::{
        VerificationBinding, VerificationRunStatus, VerificationTerminalReason,
    };
    let mut prior_verification = prior_verification;
    let reason = VerificationTerminalReason::EnvironmentBlocked;
    let blocked = VerificationBinding::Blocked { reason };
    prior_verification.status = VerificationRunStatus::Blocked;
    prior_verification.observed_final_workspace = None;
    prior_verification.terminal_reason_kind = Some(reason);
    prior_verification.checks[0].delivered_binding = Some(blocked.clone());
    prior_verification.delivered_workspace_binding = Some(blocked);
    {
        let agent = agent.lock().await;
        assert_eq!(
            agent.verification_runs(),
            std::slice::from_ref(&prior_verification)
        );
        assert_eq!(
            agent.self_review_runs(),
            std::slice::from_ref(&prior_review)
        );
    }
    persist_changed_snapshots(
        &storage,
        *state.current_session_id,
        &mut app,
        agent.clone(),
        state.signatures,
    )
    .await;
    let resumed = storage
        .load_session_snapshot(prior_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.verification_runs, [prior_verification]);
    assert_eq!(resumed.self_review_runs, [prior_review]);
    let outgoing = storage
        .load_session_snapshot(current_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outgoing.verification_runs, [outgoing_verification]);
    assert_eq!(outgoing.self_review_runs, [outgoing_review]);
    // The resume confirmation is now an ephemeral toast, not a persisted
    // transcript row — so resumes don't accumulate "Resumed session #N" lines.
    assert_eq!(
        app.notices
            .session_toast
            .as_ref()
            .map(|toast| toast.text.as_str()),
        Some(format!("Resumed session #{prior_id}.").as_str())
    );
    assert!(!app.transcript.iter().any(|item| {
        matches!(
            item,
            TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Status,
                text,
            } if text == &format!("Resumed session #{prior_id}.")
        )
    }));
}

#[tokio::test]
async fn explicit_retry_reaches_the_chosen_provider_once_and_plain_retry_restores_coding() {
    let root = tempfile::tempdir().unwrap();
    let storage = Storage::open_at(root.path().join("retry.db"))
        .await
        .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::new(ProviderRegistry::new(vec![
        Arc::new(RecordingProviderFactory::new("opencode", requests.clone())),
        Arc::new(RecordingProviderFactory::new("codex", requests.clone())),
    ]));
    let model_catalog = test_model_catalog();
    let mut store = SessionStore::load_with_storage_and_catalog(&storage, Some(&model_catalog))
        .await
        .unwrap();
    let coding_model = registry
        .lookup("opencode")
        .unwrap()
        .metadata()
        .default_model
        .to_string();
    store.set_active_model_target("opencode", None, None, &coding_model);
    store.record_mode_model("coding", None);
    assert!(
        crate::model_resolution::resolve_model_selection(
            &registry,
            &store,
            Some(&model_catalog),
            store.mode_model("coding").unwrap(),
        )
        .is_some()
    );
    store.set_model_shortcut_binding(
        "f".parse().unwrap(),
        crate::model_role::ModelShortcutBinding {
            provider_id: "codex".parse().unwrap(),
            connection_id: Some("codex".parse().unwrap()),
            model_id: Some("openai/gpt-5.5".parse().unwrap()),
            model: "gpt-5.5".into(),
            reasoning: ReasoningSelection::High,
        },
    );
    let agent = test_agent(Box::new(CompleteProvider));
    Box::pin(agent.lock().await.run(
        "recorded retry request",
        tokio_util::sync::CancellationToken::new(),
        Arc::new(NullSink),
    ))
    .await
    .unwrap();
    store.save_async().await.unwrap();
    let id = storage
        .start_session(
            root.path(),
            "opencode",
            &coding_model,
            ReasoningSelection::Default,
        )
        .await
        .unwrap();
    let session_store = Arc::new(Mutex::new(store));
    let (sender, mut events) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(sender);
    tasks.configure_session_runtime_budget(
        storage.clone(),
        Arc::new(Mutex::new(Some(id))),
        None,
        Arc::new(crate::subagent::SubagentRegistry::new()),
    );
    tasks.set_persona_model_deps(crate::tui::task::PersonaModelDeps {
        agent: agent.clone(),
        session_store: session_store.clone(),
        registry: registry.clone(),
        model_catalog: model_catalog.clone(),
        custom_agents: crate::resource::agent::shared_registry(
            crate::resource::agent::AgentRegistry::empty(),
        ),
    });
    let mut app = app();
    app.set_session_identity(id, "workspace", "");
    let deps = || RetryCommandDeps {
        agent: agent.clone(),
        sink: Arc::new(NullSink),
        session_store: session_store.clone(),
        registry: registry.clone(),
        model_catalog: model_catalog.clone(),
    };
    assert!(!retry_last_turn("/retry z", &mut app, &mut tasks, deps()).await);
    assert!(!tasks.is_busy());
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_selection BEFORE UPDATE OF model ON sessions
        BEGIN SELECT RAISE(ABORT, 'selection failure'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(retry_last_turn("/retry f", &mut app, &mut tasks, deps()).await);
    drain_tasks(&mut tasks).await;
    while let Ok(event) = events.try_recv() {
        app.reduce(AppAction::Core(CoreAction::Runtime(event)));
    }
    assert!(requests.lock().await.is_empty());
    assert_eq!(session_store.lock().await.current_kind_id(), "opencode");
    assert_eq!(
        SessionStore::load_with_storage(&storage)
            .await
            .unwrap()
            .current_kind_id(),
        "opencode"
    );
    assert_eq!(
        storage
            .session_summary(id)
            .await
            .unwrap()
            .unwrap()
            .provider_id,
        "opencode"
    );
    let mut tx = storage.begin_write().await.unwrap();
    sqlx::query("DROP TRIGGER reject_selection")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    for (input, expected) in [("/retry f", "codex"), ("/retry", "opencode")] {
        assert!(retry_last_turn(input, &mut app, &mut tasks, deps()).await);
        drain_tasks(&mut tasks).await;
        while let Ok(event) = events.try_recv() {
            app.reduce(AppAction::Core(CoreAction::Runtime(event)));
        }
        assert_eq!(app.provider, expected);
        let saved = storage.session_summary(id).await.unwrap().unwrap();
        assert_eq!(saved.provider_id, expected);
        assert_eq!(saved.model, app.model);
        assert_eq!(saved.reasoning, app.reasoning);
    }
    let recorded = requests.lock().await;
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].provider_id, "codex");
    assert_eq!(recorded[0].reasoning, ReasoningSelection::High);
    assert_eq!(recorded[1].provider_id, "opencode");
    assert!(
        recorded
            .iter()
            .all(|request| request.original_prompt_count == 1)
    );
}

#[tokio::test]
async fn resume_uses_pinned_provider_for_first_coding_request() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let model_catalog = test_model_catalog();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::new(ProviderRegistry::new(vec![
        Arc::new(RecordingProviderFactory::new("opencode", requests.clone())),
        Arc::new(RecordingProviderFactory::new("codex", requests.clone())),
    ]));

    let target_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "openai/gpt-5.5",
            ReasoningSelection::High,
        )
        .await
        .unwrap();
    storage
        .mark_session_status(target_id, SessionStatus::Completed)
        .await
        .unwrap();
    let target_cache_key = storage.conversation_cache_key(target_id).await.unwrap();
    let current_id = storage
        .start_session(
            temp_dir.path(),
            "opencode",
            "opencode/qwen3.7-max",
            ReasoningSelection::Default,
        )
        .await
        .unwrap();

    let mut global_store =
        SessionStore::load_with_storage_and_catalog(&storage, Some(&model_catalog))
            .await
            .unwrap();
    global_store.ensure_provider("opencode");
    global_store.ensure_provider("codex");
    global_store
        .session_mut("codex")
        .store_model_reasoning("openai/gpt-5.5", ReasoningSelection::Low);
    global_store.session_mut("opencode").model = "opencode/qwen3.7-max".to_string();
    global_store.set_current_kind_id("opencode");
    global_store
        .mode_models
        .insert("coding".to_string(), "opencode:qwen3.7-max".to_string());
    global_store.save_async().await.unwrap();
    let session_store = Arc::new(Mutex::new(global_store));
    let agent = test_agent(Box::new(CompleteProvider));
    let active_session_id = Arc::new(Mutex::new(Some(current_id)));
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = AppState::new(
        "opencode",
        "opencode/qwen3.7-max".to_string(),
        "workspace".to_string(),
        None,
    );

    resume_session(
        target_id,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
            memory: None,
            session_store: session_store.clone(),
            registry: registry.clone(),
            model_catalog: model_catalog.clone(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id,
        },
        &mut state,
    )
    .await
    .unwrap();

    assert_eq!(app.provider, "codex");
    assert_eq!(app.model, "openai/gpt-5.5");
    assert_eq!(app.reasoning, ReasoningSelection::High);
    let expected_context_window = {
        let resumed_store = session_store.lock().await;
        assert_eq!(resumed_store.current_kind_id(), "codex");
        assert_eq!(resumed_store.current_session().model, "openai/gpt-5.5");
        assert_eq!(
            resumed_store.current_session().reasoning,
            ReasoningSelection::High
        );
        assert!(resumed_store.mode_model("coding").is_none());
        crate::model_resolution::context_window_for_current_model_with_catalog(
            &registry,
            &resumed_store,
            Some(&model_catalog),
        )
    };
    let resumed_report = agent.lock().await.context_report();
    assert_eq!(
        resumed_report.budget_tokens,
        expected_context_window as usize
    );

    let (runtime_sender, _runtime_receiver) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_sender);
    tasks.set_persona_model_deps(crate::tui::task::PersonaModelDeps {
        agent: agent.clone(),
        session_store: session_store.clone(),
        registry,
        model_catalog: model_catalog.clone(),
        custom_agents: crate::resource::agent::shared_registry(
            crate::resource::agent::AgentRegistry::empty(),
        ),
    });
    tasks
        .start_agent_run(
            agent,
            crate::agent::UserInput::from_text("continue the pinned session"),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("resumed turn should finish");

    let first = requests
        .lock()
        .await
        .first()
        .cloned()
        .expect("first provider request should run");
    assert_eq!(first.provider_id, "codex");
    assert_eq!(first.model, "gpt-5.5");
    assert_eq!(first.reasoning, ReasoningSelection::High);
    assert_eq!(first.context_window, Some(expected_context_window));
    assert_eq!(first.conversation_cache_key, target_cache_key);

    let persisted_target = storage
        .session_summary(target_id)
        .await
        .unwrap()
        .expect("resumed session should remain persisted");
    assert_eq!(persisted_target.provider_id, "codex");
    assert_eq!(persisted_target.model, "openai/gpt-5.5");
    assert_eq!(persisted_target.reasoning, ReasoningSelection::High);
    let global_default =
        SessionStore::load_with_storage_and_catalog(&storage, Some(&model_catalog))
            .await
            .unwrap();
    assert_eq!(global_default.current_kind_id(), "opencode");
}

#[tokio::test]
async fn resume_requires_current_global_provider_authorization() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let prior_id = storage
        .start_session(
            temp_dir.path(),
            "minimax-coding-plan",
            "MiniMax-M3",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2)).await;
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
    let prior_arg = prior_id.to_string();

    apply_persistence_command(
        PersistenceCommand::Resume(&prior_arg),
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

    assert_eq!(*state.current_session_id, current_id);
    assert_eq!(*active_session_id.lock().await, Some(current_id));
    assert!(app.transcript.iter().any(|item| {
        matches!(
            item,
            TranscriptItem::CommandOutput {
                kind: CommandOutputKind::Error,
                text,
            } if text.contains("Authorize MiniMax Coding Plan before resuming session")
        )
    }));
}

#[tokio::test]
async fn resume_session_rejects_live_target_without_mutating_active_session() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let target_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "target-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .record_session_heartbeat(target_id, false)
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
    storage
        .record_session_heartbeat(current_id, false)
        .await
        .unwrap();
    let active_session_id = Arc::new(Mutex::new(Some(current_id)));
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();

    resume_session(
        target_id,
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
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();

    assert_eq!(*state.current_session_id, current_id);
    assert_eq!(*active_session_id.lock().await, Some(current_id));
    assert_eq!(
        storage
            .session_summary(current_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Active
    );
}

#[tokio::test]
async fn resume_session_provider_preparation_failure_preserves_runtime_state() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let target_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "target-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .mark_session_status(target_id, SessionStatus::Completed)
        .await
        .unwrap();
    storage
        .set_session_run_selection(
            target_id,
            "missing-provider",
            "target-model",
            crate::provider::ReasoningSelection::default(),
        )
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
    let agent = test_agent(Box::new(CompleteProvider));
    agent
        .lock()
        .await
        .restore_text_history(&[("user".to_string(), "current context".to_string())])
        .await
        .unwrap();
    let current_context = agent.lock().await.context_message_snapshot();
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    {
        let mut session = session_store.lock().await;
        session.set_current_kind_id("codex");
        session.session_mut("codex").model = "current-model".to_string();
    }
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.set_session_identity(current_id, "Current".to_string(), "keep me".to_string());
    app.transcript.push(TranscriptItem::UserMessage {
        text: "current transcript".to_string(),
    });

    let error = resume_session(
        target_id,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
            memory: None,
            session_store: session_store.clone(),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap_err();

    assert!(format!("{error:#}").contains("Unknown provider 'missing-provider'"));
    let outgoing = storage
        .load_session_snapshot(current_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        outgoing.transcript.is_empty(),
        "invalid targets must not flush the outgoing transcript"
    );
    assert!(
        outgoing.context_messages.is_empty(),
        "invalid targets must not flush the outgoing context"
    );
    assert_eq!(*state.signatures, PersistedSnapshotSignatures::default());

    assert_eq!(*state.current_session_id, current_id);
    assert_eq!(*active_session_id.lock().await, Some(current_id));
    assert_eq!(app.session.id, Some(current_id));
    assert_eq!(app.session.name, "Current");
    assert_eq!(app.session.summary, "keep me");
    assert_eq!(app.transcript.len(), 1);
    assert_eq!(
        agent.lock().await.context_message_snapshot().messages,
        current_context.messages
    );
    {
        let session = session_store.lock().await;
        assert_eq!(session.current_kind_id(), "codex");
        assert_eq!(session.current_session().model, "current-model");
    }
    assert_eq!(
        storage
            .session_summary(current_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Active
    );
    assert_eq!(
        storage
            .session_summary(target_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Completed
    );
}

#[tokio::test]
async fn resume_session_storage_failure_preserves_all_runtime_owners() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let database_path = temp_dir.path().join("bonsai.db");
    let storage = Storage::open_at(&database_path).await.unwrap();
    let target_id = storage
        .start_session(
            temp_dir.path(),
            "codex",
            "target-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .mark_session_status(target_id, SessionStatus::Completed)
        .await
        .unwrap();
    let recovery_id = crate::storage::RecoveryId::parse("tui-atomic-resume").unwrap();
    storage
        .insert_recovery_point(crate::storage::NewRecoveryPoint {
            id: &recovery_id,
            project_path: temp_dir.path(),
            repository_path: temp_dir.path(),
            worktree_path: temp_dir.path(),
            baseline_ref: "refs/bonsai/recovery/tui-test",
            source_index_tree: "test-tree",
        })
        .await
        .unwrap();
    let failure_pool = sqlx::SqlitePool::connect(&format!("sqlite://{}", database_path.display()))
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_tui_recovery_attachment BEFORE UPDATE OF session_id ON recovery_points \
         BEGIN SELECT RAISE(FAIL, 'injected TUI recovery failure'); END",
    )
    .execute(&failure_pool)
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
    let agent = test_agent(Box::new(CompleteProvider));
    agent
        .lock()
        .await
        .restore_text_history(&[("user".to_string(), "current context".to_string())])
        .await
        .unwrap();
    let current_context = agent.lock().await.context_message_snapshot();
    let session_store = Arc::new(Mutex::new(authorized_codex_store()));
    {
        let mut session = session_store.lock().await;
        session.set_current_kind_id("codex");
        session.session_mut("codex").model = "current-model".to_string();
    }
    let mut current_session_id = current_id;
    let mut signatures = PersistedSnapshotSignatures::default();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current_session_id,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.set_session_identity(current_id, "Current".to_string(), "keep me".to_string());
    app.transcript.push(TranscriptItem::UserMessage {
        text: "current transcript".to_string(),
    });

    let error = resume_session(
        target_id,
        &mut app,
        PersistenceCommandDeps {
            storage: &storage,
            agent: agent.clone(),
            memory: None,
            session_store: session_store.clone(),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
            plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
            project_root: temp_dir.path(),
            active_session_id: active_session_id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap_err();

    assert!(format!("{error:#}").contains("injected TUI recovery failure"));
    assert_eq!(*state.current_session_id, current_id);
    assert_eq!(*active_session_id.lock().await, Some(current_id));
    assert_eq!(app.session.id, Some(current_id));
    assert_eq!(app.session.name, "Current");
    assert_eq!(app.session.summary, "keep me");
    assert_eq!(app.transcript.len(), 1);
    assert_eq!(
        agent.lock().await.context_message_snapshot().messages,
        current_context.messages
    );
    {
        let session = session_store.lock().await;
        assert_eq!(session.current_kind_id(), "codex");
        assert_eq!(session.current_session().model, "current-model");
    }
    assert_eq!(
        storage
            .session_summary(current_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Active
    );
    assert_eq!(
        storage
            .session_summary(target_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Completed
    );
    assert_eq!(
        storage
            .recovery_point(&recovery_id)
            .await
            .unwrap()
            .session_id,
        None
    );
}

#[tokio::test]
async fn fallback_title_preserves_a_name_saved_during_the_turn() {
    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    let mut app = AppState::new("mock", "model".into(), ".".into(), None);
    app.set_session_identity(id, "project", "");
    db.storage
        .set_session_summary(id, "My parser")
        .await
        .unwrap();
    maybe_seed_session_title(&mut app, &db.storage, "Generated title".into()).await;
    assert_eq!(
        db.storage
            .session_summary(id)
            .await
            .unwrap()
            .unwrap()
            .summary,
        "My parser"
    );
    assert_eq!(app.current_session_title().as_deref(), Some("My parser"));
}

#[test]
fn derive_chat_title_collapses_whitespace_and_keeps_short_prompts() {
    assert_eq!(
        derive_chat_title("  fix\tthe   resume\nhandling  "),
        Some("fix the resume handling".to_string())
    );
}

#[test]
fn derive_chat_title_truncates_long_prompts_on_a_word_boundary() {
    let input = "Refactor the session picker so the title column reflects the AI-generated label instead of the project name";
    let title = derive_chat_title(input).expect("non-blank input yields a title");
    assert!(title.ends_with('…'), "expected an ellipsis: {title}");
    assert!(
        title.chars().count() <= 61,
        "title should stay bounded: {title}"
    );
    assert!(
        !title.trim_end_matches('…').ends_with(' '),
        "no trailing space before the ellipsis: {title}"
    );
    assert!(title.starts_with("Refactor the session picker"));
}

#[test]
fn derive_chat_title_rejects_blank_input() {
    assert_eq!(derive_chat_title("   \n\t  "), None);
}

#[test]
fn resume_hint_names_the_session_id() {
    let hint = format_resume_hint(crate::storage::SessionId::from_raw(42));
    assert_eq!(
        hint,
        "Resume this session: /resume 42  (or relaunch with `bonsai -c 42`)"
    );
}
