//! Usage, costs and budgets.

use super::*;

#[test]
fn budget_alert_classification_covers_model_dispatches_only() {
    for input in [
        "continue the work",
        "/continue",
        "/retry",
        "/security-review",
        "/compact",
        "/compact provider",
    ] {
        assert!(
            submitted_input_dispatches_model_work(input),
            "{input} should be gated"
        );
    }
    for input in [
        "/usage",
        "/ctx",
        "/model",
        "/compact preview",
        "/compact deterministic",
    ] {
        assert!(
            !submitted_input_dispatches_model_work(input),
            "{input} should remain available"
        );
    }
}

#[tokio::test]
async fn queued_follow_up_warns_before_starting_after_current_run() {
    let agent = test_agent(Box::new(CompleteProvider));
    agent
        .lock()
        .await
        .set_run_budget(crate::run_budget::RunBudget {
            alert_session_turns: Some(0),
            ..crate::run_budget::RunBudget::default()
        });
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.composer.set_text("queued follow-up".to_string());
    let content = app.composer.content();
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueNextInput {
            id: 1,
            text: "queued follow-up".to_string(),
            content,
            mode: AgentMode::Coding,
        },
    )));
    app.task_state = TaskState::Idle;
    let (_map_tx, map_rx) = tokio::sync::watch::channel(None::<String>);
    let mut repo_map = RepoMapInjector::new(map_rx);

    app.composer.set_text("second".into());
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueNextInput {
            id: 2,
            text: "second".into(),
            content: app.composer.content(),
            mode: AgentMode::Coding,
        },
    )));
    app.composer.set_text("draft".into());
    for _ in 0..2 {
        let started = start_pending_queued_run_if_idle(
            &mut app,
            &mut tasks,
            agent.clone(),
            Arc::new(NullSink),
            &mut repo_map,
            &ProviderRegistry::default_registry(),
            &test_model_catalog(),
        )
        .await;

        assert!(!started);
        assert_eq!(app.queue.queued_inputs.len(), 1);
        assert_eq!(app.queue.queued_inputs[0].text, "second");
        assert!(matches!(
            app.modal,
            Some(ModalKind::Picker(
                crate::tui::event::PickerModal::BudgetWarning { ref submission, .. }
            )) if submission.content.display_text == "queued follow-up"
        ));
    }
    app.reduce(AppAction::Picker(
        crate::tui::event::PickerAction::BudgetWarningMove(1),
    ));
    let submission = take_budget_warning_submission(&mut app).expect("first warning");
    assert!(matches!(submission.route, SubmissionRoute::Queue(_)));
    app.record_submission(SubmissionSource::Queue, submission.content.transcript_text);
    assert_eq!(app.input(), "draft");
    assert_eq!(app.composer.history_contents().len(), 2);
    assert_eq!(app.queue.queued_inputs[0].text, "second");
}

#[test]
fn budget_warning_keeps_custom_expansion_even_if_the_file_changes() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".bonsai/commands");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("my-note.md");
    std::fs::write(&path, "Summarize $ARGUMENTS").unwrap();
    let mut app = app();
    app.resources.custom_commands =
        crate::resource::command::SharedCommandRegistry::load(root.path(), true);
    app.composer.set_text("/my-note docs".into());
    let resolved = resolve_composer_submit(&mut app).unwrap();
    assert_eq!(resolved.route, SubmissionRoute::CustomPrompt);
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::BudgetWarning {
            submission: Box::new(resolved),
            usage: crate::run_budget::SessionBudgetUsage::default(),
            cursor: 1,
        },
    ))));
    std::fs::write(path, "Changed $ARGUMENTS").unwrap();
    let confirmed = take_budget_warning_submission(&mut app).unwrap();
    assert_eq!(confirmed.route, SubmissionRoute::CustomPrompt);
    assert_eq!(confirmed.content.transcript_text, "/my-note docs");
    assert_eq!(confirmed.content.input.text, "Summarize docs");
    assert!(take_budget_warning_submission(&mut app).is_none());
    std::fs::write(dir.join("late-note.md"), "A new command").unwrap();
    app.composer.set_text("/help".into());
    assert_eq!(
        resolve_composer_submit(&mut app).unwrap().route,
        SubmissionRoute::Composer("/help".into())
    );
    assert!(
        app.resources
            .custom_commands
            .snapshot()
            .get("late-note")
            .is_some()
    );

    app.composer.set_text("/my-note ".into());
    assert!(
        app.composer
            .insert_text_chip("private payload\nsecond line")
    );
    let resolved = resolve_composer_submit(&mut app).unwrap();
    assert!(resolved.content.input.text.contains("private payload"));
    assert!(!resolved.content.display_text.contains("private payload"));
    assert!(resolved.content.display_text.starts_with("/my-note "));
}

#[test]
fn budget_warning_safe_default_preserves_submission_and_continue_consumes_it_once() {
    let mut app = app();
    app.composer.set_text("keep this prompt".to_string());
    let submission = resolve_composer_submit(&mut app).unwrap();
    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::BudgetWarning {
            submission: Box::new(submission.clone()),
            usage: crate::run_budget::SessionBudgetUsage {
                turns: 5,
                turn_alert: Some(5),
                ..crate::run_budget::SessionBudgetUsage::default()
            },
            cursor: 0,
        },
    ))));

    assert_eq!(take_budget_warning_submission(&mut app), None);
    assert_eq!(app.composer.submission(), submission.content);
    assert!(app.transcript.is_empty());

    app.reduce(AppAction::Modal(ModalAction::OpenModal(ModalKind::Picker(
        crate::tui::event::PickerModal::BudgetWarning {
            submission: Box::new(submission.clone()),
            usage: crate::run_budget::SessionBudgetUsage {
                turns: 5,
                turn_alert: Some(5),
                ..crate::run_budget::SessionBudgetUsage::default()
            },
            cursor: 1,
        },
    ))));
    assert_eq!(take_budget_warning_submission(&mut app), Some(submission));
    assert!(take_budget_warning_submission(&mut app).is_none());
}

#[tokio::test]
async fn running_perf_and_cost_open_cached_usage_modal() {
    for command in ["/perf", "/cost"] {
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
        let yolo_mode = crate::yolo::YoloMode::new();

        let handled = handle_running_slash_command(
            command,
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
            !app.transcript
                .iter()
                .any(|item| matches!(item, TranscriptItem::CommandOutput { .. }))
        );
        assert!(matches!(
            app.modal,
            Some(ModalKind::Detail(crate::tui::event::DetailModal::PerfReport {
                ref title,
                ref lines,
            })) if title == "Usage"
                && lines.iter().any(|line| line.contains("Usage: session"))
                && lines.iter().any(|line| line.contains("session "))
        ));
    }
}

#[tokio::test]
async fn perf_command_task_opens_report_modal_without_status_message() {
    let (runtime_tx, mut runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let registry = Arc::new(ProviderRegistry::default_registry());
    let mut store = authorized_codex_store();
    store.set_current_kind_id("codex");
    let session_store = Arc::new(Mutex::new(store));
    let temp_dir = tempfile::TempDir::new().expect("temp dir should be created");

    tasks
        .start_command(
            "/perf".to_string(),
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
        panic!("expected performance report event");
    };
    let CommandOutcomeEvent::Applied {
        messages,
        open_modal:
            Some(ModalKind::Detail(crate::tui::event::DetailModal::PerfReport { title, lines })),
        ..
    } = *event
    else {
        panic!("expected performance report modal");
    };
    assert!(messages.is_empty());
    assert_eq!(title, "Performance");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("Performance: last model call"))
    );
    assert!(lines.iter().any(|line| line.contains("Usage: session")));
}

#[test]
fn session_end_usage_summary_includes_tokens_and_cost() {
    let totals = crate::agent::UsageTotals {
        prompt_tokens: 12_500,
        completion_tokens: 1_200,
        cost_micros: Some(42_000),
        ..Default::default()
    };

    let summary = session_end_usage_summary(
        crate::storage::SessionId::from_raw(7),
        "codex",
        "gpt-5.5",
        &totals,
        None,
    )
    .expect("usage should produce a session summary");

    assert_eq!(
        summary,
        "bonsai session #7 complete: codex/gpt-5.5 · sent 12,500 tok · received 1,200 tok · cost $0.0420"
    );
}

#[test]
fn session_end_usage_summary_skips_empty_sessions() {
    let totals = crate::agent::UsageTotals::default();

    assert!(
        session_end_usage_summary(
            crate::storage::SessionId::from_raw(7),
            "codex",
            "gpt-5.5",
            &totals,
            None,
        )
        .is_none()
    );
}
