//! Reviews and the findings they put on the canvas.

use super::*;

/// Regression: `/self-review <mode>` used to change state silently, which was
/// indistinguishable from a no-op — the set must confirm like the headless
/// handler does.
#[tokio::test]
async fn self_review_set_updates_state_and_confirms_in_transcript() {
    let mut app = app();
    let agent = test_agent(Box::new(CompleteProvider));
    assert_eq!(
        app.modes.self_review_mode,
        crate::self_review::SelfReviewMode::Auto
    );

    // The mode-set path ignores the picker handles, but the signature needs
    // them; build minimal valid ones.
    let catalog = test_model_catalog();
    let registry = Arc::new(crate::provider::ProviderRegistry::from_catalog(&catalog));
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let temp_dir = tempfile::tempdir().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    crate::tui::run::commands::apply_self_review_command(
        "/self-review off",
        &mut app,
        crate::tui::run::commands::SelfReviewContext {
            idle_agent: Some(&agent),
            session_store: &session_store,
            registry: &registry,
            model_catalog: &catalog,
            storage: &storage,
        },
    )
    .await;

    assert_eq!(
        app.modes.self_review_mode,
        crate::self_review::SelfReviewMode::Off
    );
    assert_eq!(
        agent.lock().await.self_review_mode(),
        crate::self_review::SelfReviewMode::Off,
        "sync_agent must mirror the mode into the live agent"
    );
    assert!(app.transcript.is_empty());
    assert!(
        app.notices
            .session_toast
            .as_ref()
            .is_some_and(|toast| toast.text.starts_with("Self-review set to")),
        "the set must confirm through a transient toast"
    );
}

#[tokio::test]
async fn general_review_saves_then_clears_canvas_before_spawn() {
    let fixture = TestFixture::new();
    init_review_repo(&fixture.project_root);
    std::fs::write(fixture.project_root.join("review.rs"), "fn changed() {}\n").unwrap();
    let (storage, session_id) = storage_with_active_session(&fixture.project_root).await;
    let canvas = sample_plan("Archive before review");
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(canvas.clone()));
    let agent = test_agent_in_project(Box::new(CompleteProvider), &fixture);
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.plan = canvas;

    let started = review_changes(
        &mut app,
        &mut tasks,
        agent,
        crate::agent::ReviewScope::Uncommitted,
        Arc::new(NullSink),
        ReviewCanvasPreflightDeps::new(&storage, session_id, &plan_store),
    )
    .await;

    assert!(started);
    assert!(tasks.is_busy(), "reviewer should spawn after the preflight");
    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    assert!(app.session.saved_plan_id.is_none());
    let saved = storage
        .saved_plans_for_project(&fixture.project_root, 10)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].title, "Archive before review");
    drain_tasks(&mut tasks).await;
}

#[tokio::test]
async fn general_review_without_diff_preserves_canvas_and_binding() {
    let fixture = TestFixture::new();
    init_review_repo(&fixture.project_root);
    let (storage, session_id) = storage_with_active_session(&fixture.project_root).await;
    let canvas = sample_plan("Keep without diff");
    let saved = storage
        .save_plan_to_library(session_id, None, &canvas, None)
        .await
        .unwrap();
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(canvas.clone()));
    let agent = test_agent_in_project(Box::new(CompleteProvider), &fixture);
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.plan = canvas.clone();
    app.session.saved_plan_id = Some(saved.id);

    let started = review_changes(
        &mut app,
        &mut tasks,
        agent,
        crate::agent::ReviewScope::Uncommitted,
        Arc::new(NullSink),
        ReviewCanvasPreflightDeps::new(&storage, session_id, &plan_store),
    )
    .await;

    assert!(!started);
    assert!(!tasks.is_busy());
    assert_eq!(app.plan, canvas);
    assert_eq!(*plan_store.lock().await, canvas);
    assert_eq!(app.session.saved_plan_id, Some(saved.id));
}

#[tokio::test]
async fn security_review_starts_with_an_empty_canvas_without_saving() {
    let fixture = TestFixture::new();
    init_review_repo(&fixture.project_root);
    std::fs::write(
        fixture.project_root.join("review.rs"),
        "fn security_change() {}\n",
    )
    .unwrap();
    let (storage, session_id) = storage_with_active_session(&fixture.project_root).await;
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    let agent = test_agent_in_project(Box::new(CompleteProvider), &fixture);
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();

    let started = security_review_changes(
        &mut app,
        &mut tasks,
        agent,
        Arc::new(NullSink),
        ReviewCanvasPreflightDeps::new(&storage, session_id, &plan_store),
    )
    .await;

    assert!(started);
    assert!(tasks.is_busy());
    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    assert!(
        storage
            .saved_plans_for_project(&fixture.project_root, 10)
            .await
            .unwrap()
            .is_empty()
    );
    drain_tasks(&mut tasks).await;
}

#[tokio::test]
async fn security_review_save_failure_preserves_canvas_and_skips_spawn() {
    let fixture = TestFixture::new();
    init_review_repo(&fixture.project_root);
    std::fs::write(
        fixture.project_root.join("review.rs"),
        "fn security_change() {}\n",
    )
    .unwrap();
    let (storage, session_id) = storage_with_active_session(&fixture.project_root).await;
    let missing_saved_plan_id = crate::storage::SavedPlanId::from_raw(i64::MAX);
    let plan = sample_plan("Keep after save failure");
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(plan.clone()));
    let agent = test_agent_in_project(Box::new(CompleteProvider), &fixture);
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.plan = plan.clone();
    app.session.saved_plan_id = Some(missing_saved_plan_id);

    let started = security_review_changes(
        &mut app,
        &mut tasks,
        agent,
        Arc::new(NullSink),
        ReviewCanvasPreflightDeps::new(&storage, session_id, &plan_store),
    )
    .await;

    assert!(!started);
    assert!(
        !tasks.is_busy(),
        "reviewer must not spawn after save failure"
    );
    assert_eq!(app.task_state, TaskState::Idle);
    assert_eq!(app.plan, plan);
    assert_eq!(*plan_store.lock().await, plan);
    assert_eq!(app.session.saved_plan_id, Some(missing_saved_plan_id));
    assert!(app.transcript.iter().any(|item| matches!(
        item,
        TranscriptItem::Error { error } if error.detail.contains("no longer exists")
    )));
}

/// Audit H1: `/self-review off` typed mid-run applies to the app mirror (the
/// authoritative value every run start pushes onto the agent).
#[tokio::test]
async fn running_self_review_off_applies_mid_run() {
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
    assert_eq!(
        app.modes.self_review_mode,
        crate::self_review::SelfReviewMode::Auto
    );
    let yolo_mode = crate::yolo::YoloMode::new();

    let handled = handle_running_slash_command(
        "/self-review off",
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
        app.modes.self_review_mode,
        crate::self_review::SelfReviewMode::Off,
        "mid-run /self-review off must apply to the app mirror"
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

#[tokio::test]
async fn self_review_delivery_barrier_precedes_parent_finalization() {
    let mut app = app();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let now = Instant::now();
    let (barrier, marker) = crate::output::OutputDeliveryBarrier::pair();
    tx.send(UiEvent::ToolStarted {
        id: "self-review-race".to_string(),
        name: "agent".to_string(),
        arguments: r#"{"agent":"self-review"}"#.to_string(),
        started_at: now,
        started_at_ms: crate::util::time::now_ms(),
    })
    .expect("self-review start should enqueue");
    tx.send(UiEvent::ToolResult {
        id: "self-review-race".to_string(),
        result: Box::new(crate::protocol::ToolResult::legacy(
            "Major: deterministic finding".to_string(),
            crate::output::ToolExecutionStatus::Succeeded,
        )),
        observed_at: now + Duration::from_millis(1),
        observed_at_ms: crate::util::time::now_ms(),
    })
    .expect("self-review finish should enqueue");
    tx.send(UiEvent::OutputDeliveryBarrier(marker))
        .expect("delivery marker should enqueue");

    let wait = barrier.wait();
    tokio::pin!(wait);
    let mut deferred = None;
    apply_ui_events_for_frame(&mut app, &mut rx, &mut deferred, &mut Vec::new());

    assert!(
        tokio::time::timeout(Duration::from_millis(1), &mut wait)
            .await
            .is_err(),
        "the parent fence must stay closed while the finish event is deferred"
    );
    let activity = app
        .tool_activity("self-review-race")
        .expect("self-review card should exist");
    assert_eq!(activity.status, ToolStatus::Running);
    assert!(activity.result.is_none());

    apply_ui_events_for_frame(&mut app, &mut rx, &mut deferred, &mut Vec::new());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut wait)
            .await
            .expect("delivery barrier should be acknowledged")
    );
    let activity = app
        .tool_activity("self-review-race")
        .expect("self-review card should remain attached");
    assert_eq!(activity.status, ToolStatus::Succeeded);
    assert_eq!(
        activity.result.as_deref(),
        Some("Major: deterministic finding")
    );

    app.reduce(AppAction::Core(CoreAction::Runtime(RuntimeEvent::Run(
        RunEvent::Finished(Ok(crate::tui::event::AgentRunOutcome::Completed)),
    ))));
    let activity = app
        .tool_activity("self-review-race")
        .expect("finalization must not orphan the self-review card");
    assert_eq!(activity.status, ToolStatus::Succeeded);
    assert_eq!(
        activity.result.as_deref(),
        Some("Major: deterministic finding")
    );
}

#[test]
fn sync_plan_store_snapshot_auto_opens_new_review_findings() {
    let mut app = app();
    app.view = View::Agent;
    app.focus = Focus::Input;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Review);
    app.task_state = TaskState::Running;

    let mut plan = app.plan.clone();
    plan.edit().add_finding(review_finding("bug"));

    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Review), &mut false);

    assert_eq!(app.view, View::Plan);
    assert_eq!(app.focus, Focus::Plan);
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(app.task_state, TaskState::Running);
    assert_eq!(app.plan.findings.len(), 1);
    assert_eq!(app.scroll.plan_scroll, u16::MAX);
}

#[test]
fn auto_opened_findings_keep_review_run_busy_while_planning_is_next_idle_mode() {
    let mut app = app();
    app.view = View::Agent;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Review);
    app.task_state = TaskState::Running;

    let mut plan = app.plan.clone();
    plan.edit().add_finding(review_finding("bug"));

    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Review), &mut false);

    assert_eq!(app.view, View::Plan);
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(app.task_state, TaskState::Running);
}

#[test]
fn sync_plan_store_snapshot_ignores_non_finding_plan_edits() {
    let mut app = app();
    app.view = View::Agent;

    let mut plan = app.plan.clone();
    plan.edit().set_section("Approach", "Do it.");

    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Review), &mut false);

    assert_eq!(app.view, View::Agent);
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.plan.sections.len(), 1);
}

#[test]
fn sync_plan_store_snapshot_ignores_findings_when_already_in_plan() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    app.reduce(AppAction::Core(CoreAction::SetFocus(Focus::Input)));

    let mut plan = app.plan.clone();
    plan.edit().add_finding(review_finding("bug"));

    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Review), &mut false);

    assert_eq!(app.view, View::Plan);
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.plan.findings.len(), 1);
}

#[test]
fn sync_plan_store_snapshot_ignores_findings_outside_review_runs() {
    let mut app = app();
    app.view = View::Agent;

    let mut plan = app.plan.clone();
    plan.edit().add_finding(review_finding("bug"));

    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Coding), &mut false);

    assert_eq!(app.view, View::Agent);
    assert_eq!(app.focus, Focus::Input);
    assert_eq!(app.plan.findings.len(), 1);
}
